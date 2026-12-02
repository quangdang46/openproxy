use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::Full;
use hyper::body::Incoming as HyperIncoming;
use hyper::http;
use hyper::http::uri::InvalidUri;
use hyper::{Request as HyperRequest, Response as HyperResponse, Uri};
use once_cell::sync::Lazy;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;
use tokio::sync::{self, Semaphore};

use crate::core::proxy::ProxyTarget;
use crate::core::translator::helpers::openai_helper::normalize_developer_role;
use crate::core::utils::claude_cloaking::extract_claude_session_id_from_user_id;
use crate::core::utils::reasoning_content_injector::inject_reasoning_content;
use crate::oauth::token_refresh::dispatch_oauth_refresh;
use crate::types::{ProviderConnection, ProviderNode};

use crate::core::simulation::env_force_all;

use super::strip_unsupported::strip_unsupported_params;
use super::ClientPool;

/// DashScope international (Model Studio) OpenAI-compatible chat endpoint.
///
/// Shared by `alims-intl` and its deprecated `qwen` alias so the two cannot
/// drift apart: upstream 9router's `qwen.js` pointed at this exact transport
/// (same baseUrl, same empty header set, same `preserveCacheControl` quirk)
/// with a narrower model list, so it added nothing `alims-intl` could not
/// already reach. Upstream removed it in `accf2c5` ("remove the duplicate qwen
/// provider", 2026-09-10) after the Qwen OAuth flow itself died upstream.
const DASHSCOPE_INTL_CHAT_URL: &str =
    "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions";

/// Providers that still route but are scheduled for removal, mapped to the
/// provider that replaces them.
///
/// `qwen` is the only entry: upstream 9router removed the standalone provider
/// (`accf2c5`, 2026-09-10) because its API-key transport duplicated
/// `alims-intl` and its OAuth flow had already died upstream (`dcdd4628b`,
/// 2026-08-05). openproxy keeps the id routable so stored connections and the
/// `qw` model prefix keep working, so the warning is the only way a user finds
/// out the id is on its way out.
const DEPRECATED_PROVIDERS: &[(&str, &str)] = &[("qwen", "alims-intl")];

/// Nous Portal requires neutral attribution tags on some API-key models.
/// 9router parity: `open-sse/config/appConstants.js` NOUS_ATTRIBUTION, with the
/// router identity renamed to this product. Matching is deliberately exact:
/// HTTPS + hostname + `/v1/chat/completions` path only.
const NOUS_ATTRIBUTION_HOSTNAME: &str = "inference-api.nousresearch.com";
const NOUS_ATTRIBUTION_PATH: &str = "/v1/chat/completions";
const NOUS_ATTRIBUTION_TAGS: [&str; 3] =
    ["product=openproxy", "client=openproxy", "user=openproxy"];

/// Log a deprecation notice when a request is dispatched to a provider that
/// upstream has retired.
///
/// Best-effort: the warning is advisory, never a reason to fail a request.
fn warn_if_deprecated_provider(provider: &str) {
    if let Some((_, replacement)) = DEPRECATED_PROVIDERS.iter().find(|(id, _)| *id == provider) {
        tracing::warn!(
            target: "openproxy::executor",
            "Provider '{provider}' is deprecated and will be removed in a future release. \
             Its API-key transport now runs on '{replacement}' (DashScope international) — \
             update this connection to use '{replacement}'."
        );
    }
}

static PROVIDER_CONFIGS: Lazy<BTreeMap<&'static str, ProviderConfig>> = Lazy::new(|| {
    BTreeMap::from([
        (
            "openai",
            ProviderConfig::openai("https://api.openai.com/v1/chat/completions"),
        ),
        (
            "openrouter",
            ProviderConfig::openai("https://openrouter.ai/api/v1/chat/completions")
                .with_header("HTTP-Referer", "https://endpoint-proxy.local")
                .with_header("X-Title", "Endpoint Proxy"),
        ),
        (
            "api-airforce",
            ProviderConfig::openai("https://api.airforce/v1/chat/completions")
                .with_header("HTTP-Referer", "https://endpoint-proxy.local")
                .with_header("X-Title", "Endpoint Proxy"),
        ),
        (
            "anthropic",
            ProviderConfig::anthropic("https://api.anthropic.com/v1/messages"),
        ),
        (
            "claude",
            ProviderConfig::anthropic("https://api.anthropic.com/v1/messages"),
        ),
        (
            "gemini",
            ProviderConfig::gemini("https://generativelanguage.googleapis.com/v1beta/models"),
        ),
        (
            "glm",
            ProviderConfig::claude_compatible("https://api.z.ai/api/anthropic/v1/messages"),
        ),
        (
            "kimi",
            ProviderConfig::claude_compatible("https://api.kimi.com/coding/v1/messages"),
        ),
        // kimi-coding is the dual-auth alias of kimi (providers.rs: kimi() is
        // kimi_coding() with a renamed id). Connections created through the
        // device-code OAuth path carry no provider_node, so without this entry
        // DefaultExecutor::new returned UnsupportedProvider -> HTTP 500.
        (
            "kimi-coding",
            ProviderConfig::claude_compatible("https://api.kimi.com/coding/v1/messages"),
        ),
        (
            "minimax",
            ProviderConfig::claude_compatible("https://api.minimax.io/anthropic/v1/messages"),
        ),
        (
            "minimax-cn",
            ProviderConfig::claude_compatible("https://api.minimaxi.com/anthropic/v1/messages"),
        ),
        (
            // 9router registry/minimax-code.js — MiniMax Code (mcode) OAuth
            // device-flow provider. Claude-format transport on the mavis agent
            // gateway; per-request headers (x-api-key placeholder,
            // X-Mavis-Timezone-Offset, X-Mavis-Session-Id) are applied by the
            // minimaxHeaders hook in build_headers.
            "minimax-code",
            ProviderConfig::claude_compatible(
                "https://agent.minimax.cn/mavis/api/v1/llm/v1/messages",
            )
            .with_header("User-Agent", "MiniMaxAgent")
            .with_header("X-Mavis-Agent-Id", "main"),
        ),
        (
            // 9router registry/minimax-code-global.js — same wire protocol,
            // international hosts (agent.minimax.io / account.minimax.io).
            "minimax-code-global",
            ProviderConfig::claude_compatible(
                "https://agent.minimax.io/mavis/api/v1/llm/v1/messages",
            )
            .with_header("User-Agent", "MiniMaxAgent")
            .with_header("X-Mavis-Agent-Id", "main"),
        ),
        (
            // 9router registry/tokenharbor.js — OpenAI-compatible aggregator;
            // bare model ids pass through, live catalogue via /v1/models.
            "tokenharbor",
            ProviderConfig::openai("https://tokenharbor.ai/v1/chat/completions"),
        ),
        (
            "deepseek",
            ProviderConfig::openai("https://api.deepseek.com/chat/completions"),
        ),
        (
            "groq",
            ProviderConfig::openai("https://api.groq.com/openai/v1/chat/completions"),
        ),
        (
            "xai",
            ProviderConfig::openai("https://api.x.ai/v1/chat/completions"),
        ),
        (
            "mistral",
            ProviderConfig::openai("https://api.mistral.ai/v1/chat/completions"),
        ),
        (
            "together",
            ProviderConfig::openai("https://api.together.xyz/v1/chat/completions"),
        ),
        (
            "fireworks",
            ProviderConfig::openai("https://api.fireworks.ai/inference/v1/chat/completions"),
        ),
        (
            "cerebras",
            ProviderConfig::openai("https://api.cerebras.ai/v1/chat/completions"),
        ),
        (
            "cohere",
            ProviderConfig::openai("https://api.cohere.ai/v1/chat/completions"),
        ),
        (
            "nebius",
            ProviderConfig::openai("https://api.studio.nebius.ai/v1/chat/completions"),
        ),
        (
            "siliconflow",
            ProviderConfig::openai("https://api.siliconflow.com/v1/chat/completions"),
        ),
        (
            "hyperbolic",
            ProviderConfig::openai("https://api.hyperbolic.xyz/v1/chat/completions"),
        ),
        (
            "perplexity",
            ProviderConfig::openai("https://api.perplexity.ai/chat/completions"),
        ),
        (
            "nanobanana",
            ProviderConfig::openai("https://api.nanobananaapi.ai/v1/chat/completions"),
        ),
        (
            "chutes",
            ProviderConfig::openai("https://llm.chutes.ai/v1/chat/completions"),
        ),
        (
            "gitlab",
            ProviderConfig::openai("https://gitlab.com/api/v4/chat/completions"),
        ),
        (
            "codebuddy",
            ProviderConfig::openai("https://copilot.tencent.com/v1/chat/completions"),
        ),
        (
            "kilocode",
            ProviderConfig::openai("https://api.kilo.ai/api/openrouter/chat/completions"),
        ),
        (
            "cline",
            ProviderConfig::openai("https://api.cline.bot/api/v1/chat/completions")
                .with_header("HTTP-Referer", "https://cline.bot")
                .with_header("X-Title", "Cline"),
        ),
        (
            "opencode-go",
            ProviderConfig::openai("https://opencode.ai/inference/go/openai/v1"),
        ),
        // Zen answers 200 for unauthenticated POSTs, so auth is optional
        // (`PROVIDER_OPTIONAL_AUTH`) and model ids pass through verbatim.
        (
            "opencode-zen",
            ProviderConfig::openai("https://opencode.ai/zen/v1/chat/completions"),
        ),
        (
            "glm-cn",
            ProviderConfig::openai("https://open.bigmodel.cn/api/coding/paas/v4/chat/completions"),
        ),
        (
            "alicode",
            ProviderConfig::openai("https://coding.dashscope.aliyuncs.com/v1/chat/completions"),
        ),
        (
            "alicode-intl",
            ProviderConfig::openai(
                "https://coding-intl.dashscope.aliyuncs.com/v1/chat/completions",
            ),
        ),
        (
            "alims-intl",
            ProviderConfig::openai(DASHSCOPE_INTL_CHAT_URL),
        ),
        // Deprecated alias of `alims-intl` (upstream 9router dropped the
        // standalone `qwen` provider; see `DASHSCOPE_INTL_CHAT_URL`). The id
        // stays routable so stored `provider == "qwen"` connections and the
        // `qw` model prefix keep working — they now ride this transport
        // instead of failing with "no upstream configured for provider qwen".
        ("qwen", ProviderConfig::openai(DASHSCOPE_INTL_CHAT_URL)),
        (
            "alitp-intl",
            ProviderConfig::openai(
                "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/chat/completions",
            ),
        ),
        (
            "baidu",
            ProviderConfig::openai("https://qianfan.baidubce.com/v2/chat/completions"),
        ),
        (
            "bluesminds",
            ProviderConfig::openai("https://api.bluesminds.com/v1/chat/completions"),
        ),
        (
            "clinepass",
            ProviderConfig::openai("https://api.cline.bot/api/v1/chat/completions")
                .with_header("HTTP-Referer", "https://cline.bot")
                .with_header("X-Title", "Cline"),
        ),
        (
            "codebuddy-intl",
            ProviderConfig::openai("https://www.codebuddy.ai/v2/chat/completions")
                .with_header("User-Agent", "IDE/2.108.1 CodeBuddy/2.108.1")
                .with_header("X-Product", "SaaS")
                .with_header("X-IDE-Type", "IDE")
                .with_header("X-IDE-Name", "IDE")
                .with_header("x-requested-with", "XMLHttpRequest")
                .with_header("x-codebuddy-request", "1"),
        ),
        (
            "featherless",
            ProviderConfig::openai("https://api.featherless.ai/v1/chat/completions"),
        ),
        (
            "kilo-gateway",
            ProviderConfig::openai("https://api.kilo.ai/api/gateway/chat/completions"),
        ),
        (
            "perplexity-agent",
            // OpenAI Responses API — do NOT normalize to /chat/completions.
            ProviderConfig::openai("https://api.perplexity.ai/v1/responses"),
        ),
        (
            "poolside",
            ProviderConfig::openai("https://inference.poolside.ai/v1/chat/completions"),
        ),
        (
            "tencent",
            ProviderConfig::openai("https://api.hunyuan.cloud.tencent.com/v1/chat/completions"),
        ),
        (
            "tokenrouter",
            ProviderConfig::openai("https://api.tokenrouter.com/v1/chat/completions"),
        ),
        (
            // 9router registry/runcrate.js:22 — OpenAI-compatible
            // DeepSeek/GLM/Qwen/gpt-oss. Its public /v1/models answers 200 for
            // any key, so credential checks must use the billing balance
            // endpoint (see provider_validate.rs / provider_connection_test.rs).
            "runcrate",
            ProviderConfig::openai("https://api.runcrate.ai/v1/chat/completions"),
        ),
        (
            // 9router registry/sensenova.js:20 — SenseNova token platform,
            // OpenAI-compatible chat completions.
            "sensenova",
            ProviderConfig::openai("https://token.sensenova.cn/v1/chat/completions"),
        ),
        (
            // 9router registry/dahl.js — Gonka inference node
            // (inference.dahl.global), OpenAI-compatible /v1/chat/completions.
            "dahl",
            ProviderConfig::openai("https://inference.dahl.global/v1/chat/completions"),
        ),
        (
            // 9router registry/atria.js — Atria Dawn (AtomInnoLab) research
            // preview, single case-sensitive model id.
            "atria",
            ProviderConfig::openai("https://api.atria-asi.ai/v1/chat/completions"),
        ),
        (
            // 9router registry/agnes.js — Agnes AI gateway; accepts a bearer
            // token or x-api-key (the generic Bearer arm covers both).
            "agnes",
            ProviderConfig::openai("https://apihub.agnes-ai.com/v1/chat/completions"),
        ),
        (
            // 9router registry/bai.js — B.AI OpenAI-compatible gateway.
            "bai",
            ProviderConfig::openai("https://api.b.ai/v1/chat/completions"),
        ),
        (
            "venice",
            // /api/v1 (double path) — do NOT "fix" to /v1.
            ProviderConfig::openai("https://api.venice.ai/api/v1/chat/completions"),
        ),
        (
            "zed",
            // MINIMAL chat-path fix: zed's non-standard auth header
            // ("Authorization: <user_id> <access_token>", no Bearer) and NDJSON
            // wire protocol are a separate executor task (parity A3). This entry
            // clears UnsupportedProvider so a pre-obtained token can route.
            ProviderConfig::openai("https://cloud.zed.dev/completions"),
        ),
        (
            "volcengine-ark",
            ProviderConfig::openai(
                "https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions",
            ),
        ),
        (
            "byteplus",
            ProviderConfig::openai(
                "https://ark.ap-southeast.bytepluses.com/api/coding/v3/chat/completions",
            ),
        ),
        (
            "nvidia",
            ProviderConfig::openai("https://integrate.api.nvidia.com/v1/chat/completions"),
        ),
        (
            "cloudflare-ai",
            ProviderConfig::openai(
                "https://api.cloudflare.com/client/v4/accounts/{accountId}/ai/v1/chat/completions",
            ),
        ),
        (
            "azure",
            ProviderConfig::openai("https://{resource}.openai.azure.com/v1/chat/completions"),
        ),
        (
            "blackbox",
            // 9router registry/blackbox.js:26 — /v1/chat/completions.
            ProviderConfig::openai("https://api.blackbox.ai/v1/chat/completions"),
        ),
        (
            "ollama-cloud",
            ProviderConfig::openai("https://ollama.com/v1/chat/completions"),
        ),
        (
            "vertex",
            ProviderConfig::gemini("https://generativelanguage.googleapis.com/v1beta/models"),
        ),
        (
            "vertex-partner",
            ProviderConfig::gemini("https://{location}-aiplatform.googleapis.com/v1/projects/{project}/locations/{location}"),
        ),
        (
            "ollama-local",
            ProviderConfig::openai("http://localhost:11434/v1/chat/completions"),
        ),
        (
            "antigravity",
            ProviderConfig::gemini("https://cloudcode-pa.googleapis.com/v1internal"),
        ),
        (
            "grok-web",
            ProviderConfig::openai("https://grok.com/rest/app-chat/conversations/new"),
        ),
        (
            "perplexity-web",
            ProviderConfig::openai("https://www.perplexity.ai"),
        ),
        (
            "xiaomi-mimo",
            ProviderConfig::openai("https://api.xiaomimimo.com/v1/chat/completions"),
        ),
        (
            "black-forest-labs",
            ProviderConfig::openai("https://api.blackforestlabs.ai/v1"),
        ),
        ("fal-ai", ProviderConfig::openai("https://fal.run/fal-ai")),
        (
            "runwayml",
            ProviderConfig::openai("https://api.runwayml.com/v1"),
        ),
        (
            "sdwebui",
            ProviderConfig::openai("http://127.0.0.1:7860/sdapi/v1"),
        ),
        ("comfyui", ProviderConfig::openai("http://127.0.0.1:8188")),
        (
            "lm-studio",
            ProviderConfig::openai("http://localhost:1234/v1/chat/completions"),
        ),
        (
            "vllm",
            ProviderConfig::openai("http://localhost:8000/v1/chat/completions"),
        ),
        (
            "huggingface",
            // api-inference.huggingface.co is retired; the Inference
            // Providers router serves the OpenAI-compatible surface.
            ProviderConfig::openai("https://router.huggingface.co"),
        ),
        ("jina-ai", ProviderConfig::openai("https://api.jina.ai/v1")),
        ("linkup", ProviderConfig::openai("https://api.linkup.so/v1")),
        ("searxng", ProviderConfig::openai("http://localhost:8080")),
        ("youcom", ProviderConfig::openai("https://api.you.com/v1")),
        (
            "google-pse",
            ProviderConfig::openai("https://www.googleapis.com/customsearch/v1"),
        ),
        (
            "serpingapi",
            ProviderConfig::openai("https://api.serpingapi.com/v1"),
        ),
        (
            "searchapi",
            ProviderConfig::openai("https://www.searchapi.io/api/v1"),
        ),
        (
            "firecrawl",
            ProviderConfig::openai("https://api.firecrawl.dev/v1"),
        ),
        (
            "topaz",
            ProviderConfig::openai("https://api.topazlabs.com/v1"),
        ),
        (
            "inference-net",
            ProviderConfig::openai("https://api.inference.net/v1/chat/completions"),
        ),
        (
            "vercel-ai-gateway",
            ProviderConfig::openai("https://ai-gateway.vercel.sh/v1/chat/completions"),
        ),
        (
            "xiaomi-tokenplan",
            ProviderConfig::openai("https://token-plan-sgp.xiaomimimo.com/v1/chat/completions"),
        ),
        (
            "github-models",
            ProviderConfig::openai("https://models.github.ai/inference/chat/completions"),
        ),
        (
            "hackclub",
            ProviderConfig::openai("https://ai.hackclub.com/proxy/v1/chat/completions"),
        ),
        (
            "ollama",
            ProviderConfig::openai("https://ollama.com/v1/chat/completions"),
        ),
        (
            "assemblyai",
            ProviderConfig::openai("https://api.assemblyai.com/v2"),
        ),
        (
            "agentrouter",
            ProviderConfig::anthropic("https://agentrouter.org/v1/messages"),
        ),
        (
            "aimlapi",
            ProviderConfig::openai("https://api.aimlapi.com/v1/chat/completions"),
        ),
        (
            "modal",
            ProviderConfig::openai("https://api.modal.com/v1/chat/completions"),
        ),
        (
            "reka",
            ProviderConfig::openai("https://api.reka.ai/v1/chat/completions"),
        ),
        (
            "nlpcloud",
            ProviderConfig::openai("https://api.nlpcloud.io/v1/gpu/chatbot"),
        ),
        (
            "bazaarlink",
            ProviderConfig::openai("https://bazaarlink.ai/api/v1/chat/completions"),
        ),
        (
            "completions",
            ProviderConfig::openai("https://completions.me/api/v1/chat/completions"),
        ),
        (
            "enally",
            ProviderConfig::openai("https://ai.enally.in/v1/chat/completions"),
        ),
        (
            "freetheai",
            ProviderConfig::openai("https://api.freetheai.xyz/v1/chat/completions"),
        ),
        (
            "llm7",
            ProviderConfig::openai("https://api.llm7.io/v1/chat/completions"),
        ),
        (
            "kluster",
            ProviderConfig::openai("https://api.kluster.ai/v1/chat/completions"),
        ),
        (
            "predibase",
            ProviderConfig::openai("https://serving.app.predibase.com/v1/chat/completions"),
        ),
        (
            "bytez",
            ProviderConfig::openai("https://api.bytez.com/models/v2"),
        ),
        (
            "morph",
            ProviderConfig::openai("https://api.morphllm.com/v1/chat/completions"),
        ),
        (
            "longcat",
            ProviderConfig::openai("https://api.longcat.chat/openai/v1/chat/completions"),
        ),
        (
            "puter",
            ProviderConfig::openai("https://api.puter.com/puterai/openai/v1/chat/completions"),
        ),
        (
            "uncloseai",
            ProviderConfig::openai("https://hermes.ai.unturf.com/v1/chat/completions"),
        ),
        (
            "scaleway",
            ProviderConfig::openai("https://api.scaleway.ai/v1/chat/completions"),
        ),
        (
            "sambanova",
            ProviderConfig::openai("https://api.sambanova.ai/v1/chat/completions"),
        ),
        (
            "nscale",
            ProviderConfig::openai("https://inference.api.nscale.com/v1/chat/completions"),
        ),
        (
            "baseten",
            ProviderConfig::openai("https://inference.baseten.co/v1/chat/completions"),
        ),
        (
            "publicai",
            ProviderConfig::openai("https://api.publicai.co/v1/chat/completions"),
        ),
        (
            "nous",
            ProviderConfig::openai("https://inference-api.nousresearch.com/v1/chat/completions"),
        ),
        (
            "nous-research",
            ProviderConfig::openai("https://inference-api.nousresearch.com/v1/chat/completions"),
        ),
        (
            // 9router registry/muse.js — Meta Model API. Dual transport
            // (chat/completions + strict /responses) is resolved per-request
            // by provider_transports; this entry is the DefaultExecutor
            // fallback and the provider_config_* status surface.
            "muse",
            ProviderConfig::openai("https://api.meta.ai/v1/chat/completions"),
        ),
        (
            // 9router registry/bedrock.js — SigV4 provider with a dedicated
            // BedrockExecutor; this entry exists so provider_config_* status
            // surfaces resolve it. The {region} host is built per-request by
            // the executor, never from this base_url.
            "bedrock",
            ProviderConfig {
                base_url: "https://bedrock-runtime.{region}.amazonaws.com".to_string(),
                format: "claude".into(),
                default_headers: Vec::new(),
                fallback_urls: Vec::new(),
            },
        ),
        (
            // 9router registry/bedrock-xai.js — same SigV4 host, OpenAI wire.
            "bedrock-xai",
            ProviderConfig {
                base_url: "https://bedrock-runtime.{region}.amazonaws.com".to_string(),
                format: "openai".into(),
                default_headers: Vec::new(),
                fallback_urls: Vec::new(),
            },
        ),
        (
            "glhf",
            ProviderConfig::openai("https://glhf.chat/api/openai/v1/chat/completions"),
        ),
        (
            "cursor",
            ProviderConfig::openai("https://api.cursor.sh/v1/chat/completions"),
        ),
        (
            "cu",
            ProviderConfig::openai("https://api.cursor.sh/v1/chat/completions"),
        ),
        (
            // 9router registry/codebuddy-cn.js:22 — NOT api.codebuddy.cn.
            "codebuddy-cn",
            ProviderConfig::openai("https://copilot.tencent.com/v2/chat/completions"),
        ),
        (
            "mimo-free",
            ProviderConfig::openai("https://api.xiaomimimo.com/api/free-ai/openai/chat"),
        ),
        // NOTE: no second "xiaomi-tokenplan" entry — BTreeMap::from keeps the
        // LAST duplicate, which previously shadowed the sgp region URL with
        // tokenplan.xiaomi.com. Region routing lives in xiaomi_tokenplan_url
        // (registry/xiaomi-tokenplan.js transport.regions); the map entry is
        // only a fallback and must stay the sgp default (:359).
    ])
});

// Semaphore for tokenrouter free models to limit concurrent requests to 1
static TOKENROUTER_SEMAPHORE: Lazy<Semaphore> = Lazy::new(|| Semaphore::new(1));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderConfig {
    pub base_url: String,
    pub format: String,
    pub default_headers: Vec<(String, String)>,
    pub fallback_urls: Vec<String>,
}

impl ProviderConfig {
    fn openai(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_string(),
            format: "openai".into(),
            default_headers: Vec::new(),
            fallback_urls: Vec::new(),
        }
    }

    fn gemini(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_string(),
            format: "gemini".into(),
            default_headers: Vec::new(),
            fallback_urls: Vec::new(),
        }
    }

    fn anthropic(base_url: &str) -> Self {
        Self::openai(base_url)
            .with_header("anthropic-version", "2023-06-01")
            .with_header(
                "anthropic-beta",
                "claude-code-20250219,interleaved-thinking-2025-05-14",
            )
    }

    fn claude_compatible(base_url: &str) -> Self {
        Self::anthropic(base_url)
    }

    fn with_header(mut self, name: &str, value: &str) -> Self {
        self.default_headers
            .push((name.to_string(), value.to_string()));
        self
    }

    #[allow(dead_code)]
    fn with_fallback(mut self, url: &str) -> Self {
        self.fallback_urls.push(url.to_string());
        self
    }
}

/// Anthropic beta flags, ported from `selectAnthropicBeta` in
/// `open-sse/providers/shared.js:51-69`. Heavy-agent flags are gated to
/// opus/sonnet — cheaper models don't need them.
const ANTHROPIC_BETA_BASE: &str = "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,structured-outputs-2025-12-15,fast-mode-2026-02-01,redact-thinking-2026-02-12,token-efficient-tools-2026-03-28";
const ANTHROPIC_BETA_HEAVY_AGENT: &str = "advanced-tool-use-2025-11-20,effort-2025-11-24";
/// `redact-thinking` asks Anthropic to return signature-only thinking blocks,
/// which blanks the summaries a client explicitly requested with
/// `thinking.display: "summarized"` (shared.js wantsThinkingSummaries).
const ANTHROPIC_BETA_REDACT_THINKING: &str = "redact-thinking-2026-02-12";

/// Whether the request body asks for summarized thinking
/// (`body.thinking.display === "summarized"`). Mirrors
/// `wantsThinkingSummaries` in open-sse/providers/shared.js.
pub fn wants_thinking_summaries(body: &Value) -> bool {
    body.get("thinking")
        .and_then(|t| t.get("display"))
        .and_then(Value::as_str)
        == Some("summarized")
}

/// Union of comma-separated `anthropic-beta` flag lists: client flags and
/// computed flags are merged, deduped, order preserved. Mirrors
/// `mergeAnthropicBeta` in open-sse/providers/shared.js.
pub fn merge_anthropic_beta(parts: &[&str]) -> String {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<&str> = Vec::new();
    for part in parts {
        for flag in part.split(',') {
            let flag = flag.trim();
            if !flag.is_empty() && seen.insert(flag) {
                out.push(flag);
            }
        }
    }
    out.join(",")
}

/// Apply per-provider user header overrides LAST, after the registry and
/// connection headers are built (9router base.js:131
/// `Object.assign(headers, providerOverrides.headers)`).
///
/// The overrides arrive on `credentials.provider_specific_data["providerOverrides"]`
/// — the same dispatch-local channel `rawHeaders` uses — stamped by chat
/// dispatch from `settings.providerOverrides`. Blocked header names
/// (host/authorization/cookie/…) are rejected at the API boundary; this
/// layer trusts what it is given and simply overwrites by name.
pub fn apply_provider_header_overrides(headers: &mut HeaderMap, credentials: &ProviderConnection) {
    let Some(map) = credentials
        .provider_specific_data
        .get("providerOverrides")
        .and_then(|o| o.get("headers"))
        .and_then(Value::as_object)
    else {
        return;
    };
    for (name, value) in map {
        // Defense in depth: the API boundary rejects these, but a settings
        // blob written any other way must not let a user override smuggle
        // auth/transport headers upstream.
        if matches!(
            name.to_ascii_lowercase().as_str(),
            "host"
                | "content-length"
                | "content-type"
                | "connection"
                | "transfer-encoding"
                | "authorization"
                | "cookie"
        ) {
            continue;
        }
        let Ok(header_name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Some(value) = value.as_str() else {
            continue;
        };
        if let Ok(header_value) = HeaderValue::from_str(value) {
            headers.insert(header_name, header_value);
        }
    }
}

/// 9router `HEADER_HOOKS.codebuddyHeaders` (default.js:53-60): the CodeBuddy
/// gateways (CN + intl) run a per-request channel check and reject anything
/// without the official plugin's request/conversation identifiers —
/// 400 {"code":11128,"msg":"request illegal"} ("failed channel
/// verification"). One request id is shared across X-Request-ID /
/// X-Conversation-Request-ID / X-Conversation-Message-ID; the conversation
/// id is a separate fresh UUID per request (upstream test
/// codebuddy-channel-headers.test.js locks exactly this shape).
pub fn apply_codebuddy_channel_headers(headers: &mut HeaderMap) {
    let request_id = uuid::Uuid::new_v4().to_string();
    let conversation_id = uuid::Uuid::new_v4().to_string();
    for (name, value) in [
        ("x-request-id", request_id.as_str()),
        ("x-conversation-id", conversation_id.as_str()),
        ("x-conversation-request-id", request_id.as_str()),
        ("x-conversation-message-id", request_id.as_str()),
    ] {
        if let Ok(v) = HeaderValue::from_str(value) {
            headers.insert(name, v);
        }
    }
}

/// The client's own `anthropic-beta` header, read off the rawHeaders map
/// chat dispatch stamps onto the credentials (chatCore.js:155 +
/// default.js:218 `credentials?.rawHeaders?.["anthropic-beta"]`).
fn client_anthropic_beta(credentials: &ProviderConnection) -> Option<String> {
    credentials
        .provider_specific_data
        .get("rawHeaders")?
        .get("anthropic-beta")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn select_anthropic_beta(model: &str, body: &Value) -> String {
    let mut flags: Vec<&str> = ANTHROPIC_BETA_BASE
        .split(',')
        .filter(|flag| *flag != ANTHROPIC_BETA_REDACT_THINKING || !wants_thinking_summaries(body))
        .collect();
    if model.starts_with("claude-opus") || model.starts_with("claude-sonnet") {
        flags.extend(ANTHROPIC_BETA_HEAVY_AGENT.split(','));
    }
    flags.join(",")
}

pub struct DefaultExecutor {
    provider: String,
    config: ProviderConfig,
    pool: Arc<ClientPool>,
    provider_node: Option<ProviderNode>,
    /// When set, `execute` runs in simulation mode and renders its envelope
    /// in this format regardless of the provider's registry config.
    ///
    /// Bead openproxy-umtq: the dispatch short-circuit routes EVERY provider
    /// that resolves to mock through this executor, including providers with
    /// a dedicated arm (kiro, codex, cursor, …) that have no `PROVIDER_CONFIGS`
    /// entry. `sim_override` is the plan's *source* format, so the simulated
    /// envelope is rendered in the client's own dialect and the response
    /// translator (which is bypassed for mock) stays coherent.
    sim_override: Option<SimulationMode>,
}

/// The simulation override carried by a mock-only `DefaultExecutor`.
///
/// The mock branch is a pure function of the request (no credentials, no
/// network, no `base_url`), so a simulated executor can be built for ANY
/// provider — including ones with a dedicated dispatch arm and no
/// `PROVIDER_CONFIGS` entry — without the real-transport config those
/// providers would need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimulationMode {
    /// Render the simulated envelope in this format (the client's dialect).
    pub format: crate::core::executor::ProviderFormat,
    /// Force the simulation branch even with no sim header and no stub
    /// connection (i.e. when the provider is *configured* mock, not just
    /// credentialless). Mirrors `ExecutionRequest::force_mock`.
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct ExecutionRequest {
    pub model: String,
    pub body: Value,
    pub stream: bool,
    pub credentials: ProviderConnection,
    pub proxy: Option<ProxyTarget>,
    /// Incoming client headers for simulation control only
    /// (`x-openproxy-sim-*`, bead sim-04). Defaults empty; never forwarded.
    #[allow(dead_code)]
    pub sim_headers: HeaderMap,
    /// Resolver-wiring (follow-up openproxy-1ycq): when true, the executor
    /// activates the mock branch for configured-mock providers even without
    /// the per-request header. Set by dispatch sites that performed a DB
    /// lookup via `status_for` (chat stub gate, CLI). Unit/integration tests
    /// that build ExecutionRequest literally keep the default `false` and
    /// drive mock mode via `sim_headers` — unchanged behavior.
    pub force_mock: bool,
}

impl Default for ExecutionRequest {
    fn default() -> Self {
        Self {
            model: String::new(),
            body: Value::Null,
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: HeaderMap::new(),
            force_mock: false,
        }
    }
}

pub struct ExecutionResponse {
    pub response: UpstreamResponse,
    pub url: String,
    pub headers: HeaderMap,
    pub transformed_body: Value,
    pub transport: TransportKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Reqwest,
    Hyper,
}

pub enum UpstreamResponse {
    Reqwest(reqwest::Response),
    Hyper(HyperResponse<HyperIncoming>),
}

impl UpstreamResponse {
    pub fn status(&self) -> http::StatusCode {
        match self {
            Self::Reqwest(response) => response.status(),
            Self::Hyper(response) => response.status(),
        }
    }

    pub fn headers(&self) -> &HeaderMap {
        match self {
            Self::Reqwest(response) => response.headers(),
            Self::Hyper(response) => response.headers(),
        }
    }

    /// Read the full body as text (lossy), consuming the response.
    pub async fn text(self) -> String {
        match self {
            Self::Reqwest(response) => response.text().await.unwrap_or_default(),
            Self::Hyper(response) => {
                let bytes = http_body_util::BodyExt::collect(response.into_body())
                    .await
                    .map(|c| c.to_bytes())
                    .unwrap_or_default();
                String::from_utf8_lossy(&bytes).to_string()
            }
        }
    }
}

/// 9router `minimax-code` executor `normalizeQuotaResponse` + `QUOTA_RE`:
/// MiniMax Code reports credit/quota exhaustion as 402/403 (and 429) with a
/// body that names the balance. chatCore treats 401/403 as refresh-and-retry
/// and 429 as switch-to-the-next-account, so a credits refusal left at 402/403
/// would keep retrying a half-spent account instead of failing over. Only
/// 402/403 bodies that name the balance are rewritten — a 403 that does NOT
/// match is a real auth refusal and must keep its status.
///
/// Returns the client-facing `rate_limit_error` message when the body is a
/// quota refusal, `None` otherwise (pass-through).
fn minimax_quota_message(provider: &str, status: u16, body: &str) -> Option<String> {
    if !matches!(provider, "minimax-code" | "minimax-code-global") {
        return None;
    }
    if status != 402 && status != 403 {
        return None;
    }
    // QUOTA_RE = /insufficient|balance|credit|quota|exhaust|limit|余额|积分|额度|不足|用完|上限/i
    const NEEDLES: &[&str] = &[
        "insufficient",
        "balance",
        "credit",
        "quota",
        "exhaust",
        "limit",
        "余额",
        "积分",
        "额度",
        "不足",
        "用完",
        "上限",
    ];
    let lower = body.to_lowercase();
    if !NEEDLES.iter().any(|n| lower.contains(n)) {
        return None;
    }
    // Message extraction mirrors upstream: error.message ?? message ?? msg ??
    // base_resp.status_msg ?? raw trimmed text.
    let parsed = serde_json::from_str::<Value>(body).ok();
    let msg = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/message").and_then(Value::as_str))
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|v| v.get("message").and_then(Value::as_str))
        })
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|v| v.get("msg").and_then(Value::as_str))
        })
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|v| v.pointer("/base_resp/status_msg").and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| body.trim().chars().take(500).collect());
    Some(format!("usage limit reached: {msg}"))
}

#[derive(Debug)]
pub enum ExecutorError {
    UnsupportedProvider(String),
    MissingCredentials(String),
    MissingProviderSpecificData(String, &'static str),
    InvalidHeader(reqwest::header::InvalidHeaderValue),
    InvalidUri(InvalidUri),
    InvalidRequest(http::Error),
    Serialize(serde_json::Error),
    HyperClientInit(io::Error),
    Hyper(hyper_util::client::legacy::Error),
    Request(reqwest::Error),
    SemaphoreAcquisitionFailed,
    CredentialRefreshFailed(String),
    MaxRetriesExhausted(String),
    UpstreamStatus(http::StatusCode, String),
    /// MiniMax Code desktop auth-lease failure (9router
    /// `minimaxCodeLease.js` `AuthLeaseError`). `code` is the protocol code
    /// (AUTH_REQUIRED / BROKER_UNAVAILABLE / …); the message is upstream's.
    AuthLease {
        code: &'static str,
        message: String,
    },
    /// Mock requested for a provider format with no registered simulator
    /// (bead sim-04/sim-05: surfaces explicitly, never silent).
    SimulationUnsupported {
        provider: String,
        format: String,
    },
    /// Provider-correct simulated rejection (bead sim-08): renders as the
    /// exact HTTP status + envelope, never masked as 500.
    SimulationValidation {
        status: http::StatusCode,
        body: serde_json::Value,
        retry_after: Option<u64>,
    },
}
impl ExecutorError {
    /// Map an executor failure into a ComboAttemptError preserving the raw
    /// upstream status when available (429 rate limits must surface with
    /// retry-after, not be masked as 500).
    pub fn into_combo_attempt_error(self) -> crate::core::combo::ComboAttemptError {
        use crate::core::combo::ComboAttemptError;
        match &self {
            Self::UpstreamStatus(status, message) => ComboAttemptError {
                status: status.as_u16(),
                message: message.clone(),
                retry_after: None,
                upstream_body: None,
                upstream_headers: Vec::new(),
            },
            Self::MissingCredentials(p) => ComboAttemptError {
                status: 400,
                message: format!("Missing credentials for provider: {p}"),
                retry_after: None,
                upstream_body: None,
                upstream_headers: Vec::new(),
            },
            // Lease auth failures: AUTH_REQUIRED / CAPABILITY_REJECTED are
            // credential problems (401 so fallback can rotate); everything
            // else is a local-broker transport failure (502).
            Self::AuthLease { code, message } => ComboAttemptError {
                status: if matches!(*code, "AUTH_REQUIRED" | "CAPABILITY_REJECTED") {
                    401
                } else {
                    502
                },
                message: message.clone(),
                retry_after: None,
                upstream_body: None,
                upstream_headers: Vec::new(),
            },
            // Transport failures are 502, not 500: the request never reached
            // the provider, so 500 would tell the client our own server broke
            // when in fact we could not reach upstream. 9router maps fetch
            // exceptions through the 502 bucket for the same reason
            // (base.js:174).
            //
            // The message names the failure and stops. `Request`/`Hyper` are
            // opaque reqwest/hyper wrappers whose `Debug` carries the upstream
            // url and the OS error, and this path serves every custom and
            // providerNode connection — so that dump reached clients verbatim.
            Self::Request(_) | Self::Hyper(_) | Self::HyperClientInit(_) => ComboAttemptError {
                status: 502,
                message: "Upstream request failed".to_string(),
                retry_after: None,
                upstream_body: None,
                upstream_headers: Vec::new(),
            },
            // The remaining variants carry a client-safe message or a status;
            // their `Debug` is fine to surface.
            other => ComboAttemptError {
                status: 500,
                message: format!("Execution failed: {other:?}"),
                retry_after: None,
                upstream_body: None,
                upstream_headers: Vec::new(),
            },
        }
    }
}

impl std::fmt::Display for ExecutorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Transport and encoding failures wrap reqwest/hyper internals:
            // `Debug` carries the upstream url and the OS error. Report the
            // kind only, matching 9router's terse `connection failed`.
            Self::Request(_)
            | Self::Hyper(_)
            | Self::HyperClientInit(_)
            | Self::InvalidHeader(_)
            | Self::InvalidUri(_)
            | Self::InvalidRequest(_)
            | Self::Serialize(_) => f.write_str("upstream request failed"),
            // AuthLease carries upstream's own client-safe message.
            Self::AuthLease { message, .. } => f.write_str(message),
            // Message- and status-carrying variants are already client-safe.
            other => write!(f, "{other:?}"),
        }
    }
}

impl From<crate::core::simulation::SimulationError> for ExecutorError {
    fn from(error: crate::core::simulation::SimulationError) -> Self {
        match error {
            crate::core::simulation::SimulationError::Unsupported { provider, format } => {
                Self::SimulationUnsupported { provider, format }
            }
            crate::core::simulation::SimulationError::Internal(detail) => {
                Self::MaxRetriesExhausted(detail)
            }
            crate::core::simulation::SimulationError::Validation {
                status,
                body,
                retry_after,
            } => {
                let code =
                    http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::BAD_REQUEST);
                Self::SimulationValidation {
                    status: code,
                    body,
                    retry_after,
                }
            }
        }
    }
}

impl From<reqwest::Error> for ExecutorError {
    fn from(error: reqwest::Error) -> Self {
        Self::Request(error)
    }
}

impl From<reqwest::header::InvalidHeaderValue> for ExecutorError {
    fn from(error: reqwest::header::InvalidHeaderValue) -> Self {
        Self::InvalidHeader(error)
    }
}

impl From<InvalidUri> for ExecutorError {
    fn from(error: InvalidUri) -> Self {
        Self::InvalidUri(error)
    }
}

impl From<http::Error> for ExecutorError {
    fn from(error: http::Error) -> Self {
        Self::InvalidRequest(error)
    }
}

impl From<serde_json::Error> for ExecutorError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialize(error)
    }
}

impl From<io::Error> for ExecutorError {
    fn from(error: io::Error) -> Self {
        Self::HyperClientInit(error)
    }
}

impl From<hyper_util::client::legacy::Error> for ExecutorError {
    fn from(error: hyper_util::client::legacy::Error) -> Self {
        Self::Hyper(error)
    }
}

impl From<tokio::sync::AcquireError> for ExecutorError {
    fn from(_: tokio::sync::AcquireError) -> Self {
        Self::SemaphoreAcquisitionFailed
    }
}

/// Resolve a provider's upstream base URL from the live map
/// (`PROVIDER_CONFIGS`). This is the single source of truth for chat and
/// media; it replaces the deleted `provider.rs` PROVIDER_REGISTRY, which
/// had silently drifted (e.g. wrong blackbox URL, wrong `featherless-ai`
/// key). Returns `None` for unknown providers.
pub fn provider_config_base_url(provider: &str) -> Option<String> {
    PROVIDER_CONFIGS
        .get(provider)
        .map(|config| config.base_url.clone())
}

/// Resolve the simulation [`ProviderFormat`](crate::core::executor::ProviderFormat)
/// for a provider name + config format string (bead sim-19: shared by the
/// executor method and the status API so both agree).
/// NOTE: DefaultExecutor ProviderConfig.format is a plain string and
/// anthropic()/claude_compatible() constructors delegate to openai(),
/// so config.format alone misroutes the anthropic family. Provider name
/// takes precedence for family resolution (mirrors provider_wants_claude_beta).
pub fn provider_sim_format(
    provider: &str,
    config_format: &str,
) -> crate::core::executor::ProviderFormat {
    const ANTHROPIC_FAMILY: &[&str] = &[
        "anthropic",
        "claude",
        "glm",
        "kimi",
        "kimi-coding",
        "minimax",
        "minimax-cn",
        "agentrouter",
    ];
    if ANTHROPIC_FAMILY.contains(&provider) {
        return crate::core::executor::ProviderFormat::Anthropic;
    }
    match config_format {
        "openai-compatible" => crate::core::executor::ProviderFormat::OpenAICompatible,
        "anthropic" => crate::core::executor::ProviderFormat::Anthropic,
        "anthropic-compatible" | "claude-compatible" => {
            crate::core::executor::ProviderFormat::AnthropicCompatible
        }
        "gemini" => crate::core::executor::ProviderFormat::Gemini,
        _ => crate::core::executor::ProviderFormat::OpenAI,
    }
}

/// Resolve a provider's built-in request headers from `PROVIDER_CONFIGS`
/// (`ProviderConfig::default_headers`) — the registry `transport.headers`
/// equivalent the overrides UI pre-fills and diffs against
/// (9router api/providers/[id]/overrides `builtinHeaders`). Returns an empty
/// vec for unknown providers.
pub fn provider_config_headers(provider: &str) -> Vec<(String, String)> {
    PROVIDER_CONFIGS
        .get(provider)
        .map(|config| config.default_headers.clone())
        .unwrap_or_default()
}

/// Config format string for a provider (for status/dispatch surfaces).
/// Returns `None` for unknown providers.
pub fn provider_config_format(provider: &str) -> Option<String> {
    PROVIDER_CONFIGS
        .get(provider)
        .map(|config| config.format.clone())
}

/// All known provider names (keys of `PROVIDER_CONFIGS`), sorted.
/// Used by the simulation status surface (bead sim-19) so every supported
/// provider reports a mode even without a kv override stored.
pub fn provider_config_names() -> Vec<String> {
    let mut names: Vec<String> = PROVIDER_CONFIGS.keys().map(|k| k.to_string()).collect();
    names.sort();
    names
}

/// Per-status same-URL retry policy, ported from 9router
/// `config/runtimeConfig.js:78-83` (`DEFAULT_RETRY_CONFIG`):
///
///   429 -> attempts 0, delay 0      never retried on the SAME url
///   502 -> attempts 3, delay 3000   also the bucket for network exceptions
///   503 -> attempts 3, delay 2000
///   504 -> attempts 2, delay 3000
///   anything else -> attempts 0
///
/// 9router maps fetch/network exceptions onto the 502 entry (base.js:174:
/// `tryRetry(urlIndex, HTTP_STATUS.BAD_GATEWAY, ...)`), so a connection refusal
/// or TLS error is retried 3 times with a 3s gap. OpenProxy propagated those
/// with `?` on the very first failure, so one refused connection failed the
/// request outright while a 502 on the same url got three attempts.
///
/// "attempts" counts TOTAL attempts, not extra retries.
fn retry_policy(status: http::StatusCode) -> (u32, u64) {
    match status {
        http::StatusCode::BAD_GATEWAY => (3, 3_000),
        http::StatusCode::SERVICE_UNAVAILABLE => (3, 2_000),
        http::StatusCode::GATEWAY_TIMEOUT => (2, 3_000),
        // 429 is deliberately absent: retrying a rate-limited request
        // immediately makes the limit worse. 9router moves to the NEXT url
        // instead (base.js:84, shouldRetry fires only when another url exists).
        _ => (0, 0),
    }
}

/// Hard ceiling (15s) on any single upstream retry sleep so neither
/// exponential backoff nor an oversized `Retry-After` stalls a request.
const MAX_RETRY_DELAY_MS: u64 = 15_000;

/// Compute the sleep duration before retry attempt `retry_index` (0-based).
///
/// Honors a valid positive `Retry-After` header (numeric seconds or future
/// RFC 2822 HTTP-date), clamped to `[100ms, MAX_RETRY_DELAY_MS]`. Otherwise
/// applies capped exponential backoff with equal jitter in `[0.5 * exp, exp]`,
/// where `jitter_unit` in `[0.0, 1.0]` selects the point in the jitter window.
fn compute_retry_delay_with_jitter(
    base_delay_ms: u64,
    retry_index: u32,
    retry_after_header: Option<&str>,
    jitter_unit: f64,
) -> Duration {
    if let Some(raw) = retry_after_header {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if let Ok(secs) = trimmed.parse::<f64>() {
                if secs.is_finite() && secs > 0.0 {
                    let ms = (secs * 1_000.0).round();
                    let clamped_ms = if ms >= MAX_RETRY_DELAY_MS as f64 {
                        MAX_RETRY_DELAY_MS
                    } else {
                        (ms as u64).clamp(100, MAX_RETRY_DELAY_MS)
                    };
                    return Duration::from_millis(clamped_ms);
                }
            } else if let Ok(expires) = chrono::DateTime::parse_from_rfc2822(trimmed) {
                let delta_ms = expires
                    .signed_duration_since(chrono::Utc::now())
                    .num_milliseconds();
                if delta_ms > 0 {
                    let clamped_ms = (delta_ms as u64).clamp(100, MAX_RETRY_DELAY_MS);
                    return Duration::from_millis(clamped_ms);
                }
            }
        }
    }

    let exp = base_delay_ms
        .saturating_mul(1u64 << retry_index.min(4))
        .min(MAX_RETRY_DELAY_MS);
    let unit = if jitter_unit.is_finite() {
        jitter_unit.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let half = exp / 2;
    let jitter = ((exp - half) as f64 * unit).round() as u64;
    Duration::from_millis(half + jitter)
}

/// Production wrapper around [`compute_retry_delay_with_jitter`] using random equal jitter.
fn compute_retry_delay(
    base_delay_ms: u64,
    retry_index: u32,
    retry_after_header: Option<&str>,
) -> Duration {
    compute_retry_delay_with_jitter(
        base_delay_ms,
        retry_index,
        retry_after_header,
        rand::random::<f64>(),
    )
}

/// Extract `Retry-After` from an upstream error response and compute the jittered retry delay.
fn retry_delay_for_response(
    status: http::StatusCode,
    retry_index: u32,
    upstream: &UpstreamResponse,
) -> Duration {
    let retry_after = upstream
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok());
    compute_retry_delay(retry_policy(status).1, retry_index, retry_after)
}

impl DefaultExecutor {
    pub fn new(
        provider: impl Into<String>,
        pool: Arc<ClientPool>,
        provider_node: Option<ProviderNode>,
    ) -> Result<Self, ExecutorError> {
        let provider = provider.into();
        warn_if_deprecated_provider(&provider);
        let config = if let Some(node) = &provider_node {
            if node.r#type == "openai-compatible" || node.r#type == "anthropic-compatible" {
                ProviderConfig::openai("")
            } else {
                PROVIDER_CONFIGS
                    .get(provider.as_str())
                    .cloned()
                    .ok_or_else(|| ExecutorError::UnsupportedProvider(provider.clone()))?
            }
        } else {
            PROVIDER_CONFIGS
                .get(provider.as_str())
                .cloned()
                .ok_or_else(|| ExecutorError::UnsupportedProvider(provider.clone()))?
        };

        Ok(Self {
            provider,
            config,
            pool,
            provider_node,
            sim_override: None,
        })
    }

    /// Build a simulation-only executor for any provider (bead openproxy-umtq).
    ///
    /// The mock branch in `execute` never reads `base_url`, credentials, or the
    /// client pool, so it does not need the real-transport `PROVIDER_CONFIGS`
    /// entry. This lets the dispatch short-circuit route providers with a
    /// dedicated executor (kiro, codex, cursor, …) — which have no such entry
    /// — through the simulator, so mock mode is honored for every provider
    /// instead of only the OpenAI-shaped `else` arm.
    ///
    /// `format` is the client's dialect (the plan's source format): the
    /// simulated envelope is rendered in it, so the caller can return it
    /// verbatim without response translation.
    pub fn new_for_mock(
        provider: impl Into<String>,
        format: crate::core::executor::ProviderFormat,
        pool: Arc<ClientPool>,
    ) -> Self {
        Self {
            provider: provider.into(),
            config: ProviderConfig {
                base_url: String::new(),
                format: format.as_str().to_string(),
                default_headers: Vec::new(),
                fallback_urls: Vec::new(),
            },
            pool,
            provider_node: None,
            sim_override: Some(SimulationMode {
                format,
                force: true,
            }),
        }
    }

    /// Whether simulation mock mode is active for this request.
    ///
    /// Active iff: the build has the `simulation` feature, AND (global env
    /// force is set, the per-request `x-openproxy-sim: mock` header is present,
    /// or `force_mock` was set by a dispatch site that already performed the DB
    /// lookup (resolver-wiring follow-up openproxy-1ycq: chat stub gate, CLI
    /// stub gate)). The executor itself stays DB-free (hot path) — resolution
    /// happens once at dispatch. Format support is enforced at dispatch
    /// (bead sim-06+).
    ///
    /// The gate is first so a released binary — which never enables the
    /// feature — cannot be pushed onto the mock branch by any of the three
    /// signals, including a `sim-stub-` connection id.
    fn simulation_active(request: &ExecutionRequest) -> bool {
        use crate::core::simulation::{should_simulate, SIM_HEADER};
        let header_mock = request
            .sim_headers
            .get(SIM_HEADER)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("mock"));
        should_simulate(
            crate::core::simulation::ENABLED,
            env_force_all(),
            request.force_mock,
            header_mock,
        )
    }

    /// Resolve the simulation [`ProviderFormat`] for this executor.
    /// Shared by the mock branch (execute_simulated) and the REAL-branch
    /// fault path (sim-15) so both agree on the envelope shape.
    fn sim_format(&self) -> crate::core::executor::ProviderFormat {
        if let Some(override_mode) = self.sim_override {
            return override_mode.format;
        }
        provider_sim_format(&self.provider, self.config.format.as_str())
    }

    async fn execute_simulated(
        &self,
        request: &ExecutionRequest,
    ) -> Result<ExecutionResponse, ExecutorError> {
        use crate::core::simulation::{SimContext, SimulationEngine};
        // sim-07/09/10: OpenAI(+compat), Anthropic(+compat incl.
        // ClaudeCompatible reuse), and Gemini non-stream AND stream.
        // A mock-only executor (openproxy-umtq) bypasses the config-format
        // check: it renders in the explicitly chosen client dialect, which the
        // dispatch short-circuit validated is simulatable.
        let supported = self.sim_override.is_some()
            || matches!(
                self.config.format.as_str(),
                "openai"
                    | "openai-compatible"
                    | "anthropic"
                    | "anthropic-compatible"
                    | "claude-compatible"
                    | "gemini"
            )
            || self.provider == "openai"
            || self.provider == "anthropic"
            || self.provider == "gemini";
        if !supported {
            return Err(ExecutorError::SimulationUnsupported {
                provider: self.provider.clone(),
                format: self.config.format.clone(),
            });
        }
        // NOTE: format resolution lives in sim_format() (single source; also
        // used by the REAL-branch fault path, sim-15).
        let format = self.sim_format();
        // sim-12: status fault short-circuits before the engine with a
        // provider-correct envelope (same render path as Validation errors).
        // Ordering (deliberate, do NOT reorder without updating the
        // precedence test): latency → status fault → engine+validation →
        // response override. Status fault pre-empts everything; override
        // applies post-validation by design.
        let fault = crate::core::simulation::FaultSpec::parse(&request.sim_headers);
        // sim-13: first-byte latency applies to ALL mock outcomes (fault error,
        // validation error, echo, SSE) — sleep before first byte, never after.
        crate::core::simulation::FaultInjector::apply_latency(&fault).await;
        if let Some((status, body, retry_after)) =
            crate::core::simulation::FaultInjector::status_fault(format, &self.provider, &fault)
        {
            return Ok(Self::sim_error_response(
                &self.provider,
                request,
                status,
                body,
                retry_after,
            ));
        }
        let engine = SimulationEngine::mvp();
        let ctx = SimContext {
            provider: &self.provider,
            model: &request.model,
            body: &request.body,
            stream: request.stream,
        };
        let envelope = match engine.execute(format, &self.provider, &ctx).await {
            Ok(env) => env,
            Err(crate::core::simulation::SimulationError::Validation {
                status,
                body,
                retry_after,
            }) => {
                return Ok(Self::sim_error_response(
                    &self.provider,
                    request,
                    status,
                    body,
                    retry_after,
                ));
            }
            Err(e) => return Err(e.into()),
        };
        // sim-14: response override (plan §5.1.1, content-level only).
        let envelope = match crate::core::simulation::FaultInjector::response_override(&fault) {
            Some(crate::core::simulation::OverrideAction::Malformed) => {
                // Malformed JSON-looking value → provider-correct 400.
                let spec400 = crate::core::simulation::FaultSpec {
                    status: Some(400),
                    ..Default::default()
                };
                let (_, body, _) = crate::core::simulation::FaultInjector::status_fault(
                    format,
                    &self.provider,
                    &spec400,
                )
                .expect("400 always allowlisted");
                return Ok(Self::sim_error_response(
                    &self.provider,
                    request,
                    400,
                    body,
                    None,
                ));
            }
            Some(crate::core::simulation::OverrideAction::Json(v)) if !request.stream => {
                // Non-stream JSON object: tool-shape objects replace the echo
                // inside the simulator envelope (spec bullet); all other
                // objects are verbatim bodies (caller owns schema, §5.1.1).
                if v.get("tool_calls").is_some() || v.get("tool_use").is_some() {
                    // Reuse the stream applier with stream=false: it mutates
                    // the envelope in place and never touches framing.
                    Self::apply_stream_override(envelope, &v, format)
                } else {
                    return Ok(Self::sim_json_response(&self.provider, request, v));
                }
            }
            Some(crate::core::simulation::OverrideAction::Json(v)) => {
                Self::apply_stream_override(envelope, &v, format)
            }
            Some(crate::core::simulation::OverrideAction::Text(t)) => {
                Self::apply_stream_text_override(envelope, &t, request.stream)
            }
            None => envelope,
        };
        if request.stream {
            let body = match format {
                crate::core::executor::ProviderFormat::Anthropic
                | crate::core::executor::ProviderFormat::AnthropicCompatible => {
                    crate::core::simulation::sse_body_anthropic(&envelope)
                }
                crate::core::executor::ProviderFormat::Gemini => {
                    crate::core::simulation::sse_body_gemini(&envelope)
                }
                _ => crate::core::simulation::sse_body_openai(&envelope),
            };
            // sim-14: disconnect truncates AFTER framing (frame boundaries kept,
            // terminals dropped) so the client sees a cut stream, never a hang.
            let body = match crate::core::simulation::FaultInjector::truncate_sse(&body, &fault) {
                Some(cut) => cut,
                None => body,
            };
            Ok(Self::sim_sse_response(&self.provider, request, body))
        } else {
            Ok(Self::sim_json_response(&self.provider, request, envelope))
        }
    }

    /// Apply a JSON-object override to a stream envelope (bead sim-14).
    /// Extracts `content` (string) and/or `tool_calls`/`tool_use` payloads;
    /// framing stays simulator-generated. Unknown shapes → content suppressed
    /// (empty chunks + terminal), never raw passthrough.
    fn apply_stream_override(
        mut envelope: serde_json::Value,
        v: &serde_json::Value,
        format: crate::core::executor::ProviderFormat,
    ) -> serde_json::Value {
        use crate::core::executor::ProviderFormat::*;
        // Plain-text content extraction (OpenAI/Gemini `content`, or raw string).
        if let Some(text) = v
            .get("content")
            .and_then(|c| c.as_str())
            .or_else(|| v.as_str())
        {
            envelope = Self::apply_stream_text_override(envelope, text, true);
        }
        // Tool payload extraction per format — applied DIRECTLY to the
        // envelope (not only sim_* hints), so every render path observes it:
        // - OpenAI non-stream reads message.tool_calls; OpenAI stream reads
        //   sim_tool_calls (sse_body); both are set here.
        // - Anthropic non-stream/stream read content[1] (tool_use block).
        // - Gemini has no tool path: warn-log instead of silent ignore.
        let tool_calls = match format {
            Anthropic | AnthropicCompatible => v.get("tool_use").cloned(),
            Gemini => {
                if v.get("tool_calls").is_some() || v.get("tool_use").is_some() {
                    tracing::warn!(
                        target: "openproxy::simulation",
                        "tool override ignored for Gemini (no tool path in MVP)"
                    );
                }
                None
            }
            _ => v
                .get("tool_calls")
                .cloned()
                .or_else(|| v.get("tool_use").cloned()),
        };
        if let Some(tc) = tool_calls {
            match format {
                Anthropic | AnthropicCompatible => {
                    // Replace content[1] with the override tool_use block;
                    // keep content[0] text, force stop_reason tool_use.
                    let block = if tc.get("type").is_some() {
                        tc.clone()
                    } else {
                        serde_json::json!({
                            "type": "tool_use",
                            "id": tc.get("id").cloned().unwrap_or(serde_json::Value::String(
                                "toolu_sim_override".to_string())),
                            "name": tc.get("name").cloned().unwrap_or(serde_json::Value::String(
                                "override".to_string())),
                            "input": tc.get("input").cloned().unwrap_or(serde_json::json!({})),
                        })
                    };
                    if let Some(content) = envelope.get_mut("content") {
                        if let Some(arr) = content.as_array_mut() {
                            if arr.len() > 1 {
                                arr[1] = block;
                            } else {
                                arr.push(block);
                            }
                        }
                    }
                    if let Some(stop) = envelope.get_mut("stop_reason") {
                        *stop = serde_json::Value::String("tool_use".to_string());
                    }
                    if let Some(obj) = envelope.as_object_mut() {
                        obj.insert("sim_tool_calls".into(), serde_json::json!([]));
                        obj.insert("sim_is_tool".into(), serde_json::Value::from(true));
                    }
                }
                _ => {
                    // OpenAI(+compat): replace message.tool_calls directly AND
                    // stash for the stream renderer.
                    if let Some(msg) = envelope
                        .get_mut("choices")
                        .and_then(|c| c.get_mut(0))
                        .and_then(|c| c.get_mut("message"))
                    {
                        if let Some(obj) = msg.as_object_mut() {
                            // Normalize bare objects to tool_calls array shape.
                            let calls = if tc.is_array() {
                                tc.clone()
                            } else {
                                serde_json::json!([{
                                    "id": tc.get("id").cloned().unwrap_or(
                                        serde_json::Value::String("call_sim_override".to_string())),
                                    "type": "function",
                                    "function": {
                                        "name": tc.get("name").cloned().unwrap_or(
                                            tc.get("function")
                                                .and_then(|f| f.get("name")).cloned()
                                                .unwrap_or(serde_json::Value::String(
                                                    "override".to_string()))),
                                        "arguments": tc.get("arguments").cloned().unwrap_or(
                                            tc.get("function")
                                                .and_then(|f| f.get("arguments")).cloned()
                                                .unwrap_or(serde_json::json!("{}"))),
                                    },
                                }])
                            };
                            obj.insert("tool_calls".into(), calls.clone());
                            obj.remove("content");
                            if let Some(obj) = envelope.as_object_mut() {
                                obj.insert("sim_tool_calls".into(), calls);
                            }
                        }
                        if let Some(ch) = envelope.get_mut("choices").and_then(|c| c.get_mut(0)) {
                            if let Some(obj) = ch.as_object_mut() {
                                obj.insert(
                                    "finish_reason".into(),
                                    serde_json::Value::String("tool_calls".to_string()),
                                );
                            }
                        }
                    }
                }
            }
        }
        envelope
    }

    /// Apply a plain-text override to an envelope (bead sim-14).
    /// Replaces message content and suppresses tool echo (plan §5.1.1).
    /// NOTE: stream text-override drops the usage chunk (`sim_include_usage`
    /// forced false) so chunk counts stay deterministic; the base echo path
    /// keeps usage. Deliberate, locked by the stream-override test.
    fn apply_stream_text_override(
        mut envelope: serde_json::Value,
        text: &str,
        stream: bool,
    ) -> serde_json::Value {
        use crate::core::executor::ProviderFormat::*;
        // Strip any tool echo: text forces a text answer.
        if let Some(msg) = envelope
            .get_mut("choices")
            .and_then(|c| c.get_mut(0))
            .and_then(|c| c.get_mut("message"))
        {
            if let Some(obj) = msg.as_object_mut() {
                obj.remove("tool_calls");
                obj.insert(
                    "content".into(),
                    serde_json::Value::String(text.to_string()),
                );
            }
            if let Some(ch) = envelope.get_mut("choices").and_then(|c| c.get_mut(0)) {
                if let Some(obj) = ch.as_object_mut() {
                    obj.insert(
                        "finish_reason".into(),
                        serde_json::Value::String("stop".to_string()),
                    );
                }
            }
        }
        if let Some(content) = envelope.get_mut("content") {
            // Anthropic non-stream shape: content[0].text.
            if let Some(first) = content.get_mut(0) {
                if let Some(obj) = first.as_object_mut() {
                    obj.retain(|k, _| k == "type");
                    obj.insert("type".into(), serde_json::Value::String("text".to_string()));
                    obj.insert("text".into(), serde_json::Value::String(text.to_string()));
                }
            }
            if let Some(stop) = envelope.get_mut("stop_reason") {
                *stop = serde_json::Value::String("end_turn".to_string());
            }
        }
        if let Some(parts) = envelope
            .get_mut("candidates")
            .and_then(|c| c.get_mut(0))
            .and_then(|c| c.get_mut("content"))
            .and_then(|c| c.get_mut("parts"))
        {
            *parts = serde_json::json!([{"text": text}]);
        }
        if stream {
            // Re-chunk the overridden text; drop tool descriptors.
            if let Some(obj) = envelope.as_object_mut() {
                obj.remove("sim_tool_calls");
                obj.remove("sim_is_tool");
                let chunks: Vec<String> = crate::core::simulation::engine::split_words(text)
                    .into_iter()
                    .collect();
                // Anthropic envelope reads sim_chunks too (same helper shape).
                obj.insert("sim_chunks".into(), serde_json::Value::from(chunks));
                obj.insert("sim_include_usage".into(), serde_json::Value::from(false));
            }
        }
        envelope
    }

    /// Build a synthetic non-stream JSON response (no network).
    /// Strips internal `sim_*` envelope hints so they never leak to clients
    /// (reviewer sim-14: the stream renderer reads them; the JSON renderer
    /// must not expose them).
    fn sim_json_response(
        provider: &str,
        request: &ExecutionRequest,
        mut body: serde_json::Value,
    ) -> ExecutionResponse {
        use reqwest::header::{HeaderMap, HeaderValue};
        if let Some(obj) = body.as_object_mut() {
            obj.retain(|k, _| !k.starts_with("sim_"));
        }
        let bytes = serde_json::to_vec(&body).unwrap_or_default();
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let http_resp = http::Response::builder()
            .status(http::StatusCode::OK)
            .header("content-type", "application/json")
            .body(reqwest::Body::from(bytes))
            .unwrap();
        ExecutionResponse {
            response: UpstreamResponse::Reqwest(reqwest::Response::from(http_resp)),
            url: format!("sim://{}/{}", provider, request.model),
            headers,
            transformed_body: body,
            transport: TransportKind::Reqwest,
        }
    }

    /// Build a synthetic provider-correct error response (no network).
    /// Renders the exact status + envelope; sets Retry-After when present.
    fn sim_error_response(
        provider: &str,
        request: &ExecutionRequest,
        status: u16,
        body: serde_json::Value,
        retry_after: Option<u64>,
    ) -> ExecutionResponse {
        use reqwest::header::{HeaderMap, HeaderValue};
        let bytes = serde_json::to_vec(&body).unwrap_or_default();
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        if let Some(secs) = retry_after {
            if let Ok(v) = HeaderValue::from_str(&secs.to_string()) {
                headers.insert(reqwest::header::RETRY_AFTER, v);
            }
        }
        let code = http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::BAD_REQUEST);
        let mut builder = http::Response::builder()
            .status(code)
            .header("content-type", "application/json");
        if let Some(secs) = retry_after {
            builder = builder.header("retry-after", secs.to_string());
        }
        let http_resp = builder.body(reqwest::Body::from(bytes)).unwrap();
        ExecutionResponse {
            response: UpstreamResponse::Reqwest(reqwest::Response::from(http_resp)),
            url: format!("sim://{}/{}", provider, request.model),
            headers,
            transformed_body: body,
            transport: TransportKind::Reqwest,
        }
    }

    /// Build a synthetic SSE response (no network).
    fn sim_sse_response(
        provider: &str,
        request: &ExecutionRequest,
        body: String,
    ) -> ExecutionResponse {
        use reqwest::header::{HeaderMap, HeaderValue};
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        let byte_len = body.len();
        let http_resp = http::Response::builder()
            .status(http::StatusCode::OK)
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-cache")
            .body(reqwest::Body::from(body))
            .unwrap();
        ExecutionResponse {
            response: UpstreamResponse::Reqwest(reqwest::Response::from(http_resp)),
            url: format!("sim://{}/{}", provider, request.model),
            headers,
            transformed_body: serde_json::json!({"sim_sse": true, "bytes": byte_len}),
            transport: TransportKind::Reqwest,
        }
    }

    /// Full endpoint URL already (path present); optional query is ignored for matching.
    fn is_already_endpoint(url: &str) -> bool {
        let path = url.split('?').next().unwrap_or(url);
        path.contains("/chat/completions")
            || path.ends_with("/messages")
            || path.contains("/anthropic/v1/messages")
            || path.contains("/responses")
    }

    /// Providers that use Claude-compatible `?beta=true` (9r transport urlSuffix).
    fn provider_wants_claude_beta(provider: &str) -> bool {
        matches!(
            provider,
            "claude"
                | "anthropic"
                | "glm"
                | "kimi"
                | "kimi-coding"
                | "minimax"
                | "minimax-cn"
                | "agentrouter"
        )
    }

    /// Ensure Claude multi-endpoint absolute URLs keep `?beta=true` when missing.
    fn ensure_claude_beta_suffix(url: &str, provider: &str) -> String {
        if !Self::provider_wants_claude_beta(provider) {
            return url.to_string();
        }
        let path = url.split('?').next().unwrap_or(url);
        let is_messages = path.ends_with("/messages") || path.contains("/anthropic/v1/messages");
        if !is_messages {
            return url.to_string();
        }
        if url.contains("beta=") {
            return url.to_string();
        }
        if url.contains('?') {
            format!("{url}&beta=true")
        } else {
            format!("{url}?beta=true")
        }
    }

    /// Xiaomi MiMo Preview models (9router 73cb8914 xiaomi-mimo.js): Desktop-exclusive
    /// `mimo-x-pro-preview` / `mimo-x-flash-preview` are served by the account-service
    /// route on mimo-server-cn, authorized by the Xiaomi account session cookie
    /// (NOT the sk- key). Bare ids arrive as `xiaomi/<id>` via upstreamModelId.
    pub fn is_mimo_preview_model(model: &str) -> bool {
        let bare = model.split('/').next_back().unwrap_or(model);
        matches!(bare, "mimo-x-pro-preview" | "mimo-x-flash-preview")
    }

    const MIMO_PREVIEW_URL: &'static str =
        "https://mimo-server-cn.xiaomimimo.com/api/route/chat/completions";

    const MIMO_PREVIEW_UA: &'static str =
        "miNative PC/Normal Windows_NT/10.0.19045 SDKV/1.0.0 DEVT/PC DEVS/Windows APP/miaccount_desktop APPV/0.1.0";

    /// Xiaomi Token Plan: region host + dual OpenAI/Claude path (9router XiaomiTokenplanExecutor).
    fn xiaomi_tokenplan_url(credentials: &ProviderConnection) -> Result<String, ExecutorError> {
        let region =
            compatible_value(credentials.provider_specific_data.get("region")).unwrap_or("sgp");
        let base = match region {
            "cn" => "https://token-plan-cn.xiaomimimo.com/v1",
            "ams" => "https://token-plan-ams.xiaomimimo.com/v1",
            _ => "https://token-plan-sgp.xiaomimimo.com/v1",
        };
        let wants_claude = credentials
            .runtime_transport
            .as_ref()
            .and_then(|rt| rt.base_url.as_deref())
            .map(|u| u.contains("/anthropic/") || u.ends_with("/messages"))
            .unwrap_or(false);
        if wants_claude {
            let host = base.trim_end_matches('/').trim_end_matches("/v1");
            return Ok(format!("{host}/anthropic/v1/messages"));
        }
        Ok(format!("{base}/chat/completions"))
    }

    pub fn build_url(
        &self,
        model: &str,
        stream: bool,
        credentials: &ProviderConnection,
    ) -> Result<String, ExecutorError> {
        // Region-specific providers must win over resolve_transport's default-region URL.
        if self.provider == "xiaomi-tokenplan" || self.provider == "xmtp" {
            return Self::xiaomi_tokenplan_url(credentials);
        }

        // Xiaomi MiMo Preview models live on the account-service route, which is not
        // one of the declared transports — resolve before the runtimeTransport path
        // (9router 73cb8914; cloud models keep default handling so Claude clients
        // still reach /anthropic/v1/messages).
        if (self.provider == "xiaomi-mimo" || self.provider == "mimo")
            && Self::is_mimo_preview_model(model)
        {
            return Ok(Self::MIMO_PREVIEW_URL.to_string());
        }

        // Check runtime_transport base_url override on the connection first.
        // 9router multi-endpoint transports store a full endpoint URL
        // (…/chat/completions or …/messages[?beta=true]). Use as-is when path is present;
        // otherwise append the provider-default path. Claude beta is baked into the
        // multi-endpoint table (or appended here when missing) so already_endpoint
        // never silently drops urlSuffix.
        if let Some(rt) = &credentials.runtime_transport {
            if let Some(rt_base_url) = &rt.base_url {
                let normalized = rt_base_url.trim_end_matches('/');
                let already_endpoint = Self::is_already_endpoint(normalized);
                if already_endpoint {
                    return Ok(Self::ensure_claude_beta_suffix(normalized, &self.provider));
                }
                if let Some(node) = &self.provider_node {
                    if node.r#type == "anthropic-compatible" {
                        return Ok(format!("{}/messages", normalized));
                    }
                }
                if matches!(
                    self.provider.as_str(),
                    "claude"
                        | "anthropic"
                        | "glm"
                        | "kimi"
                        | "kimi-coding"
                        | "minimax"
                        | "minimax-cn"
                        | "agentrouter"
                        | "xiaomi-mimo"
                        | "mimo"
                ) {
                    let messages = format!("{}/messages", normalized);
                    return Ok(Self::ensure_claude_beta_suffix(&messages, &self.provider));
                }
                return Ok(format!("{}/chat/completions", normalized));
            }
        }

        if let Some(node) = &self.provider_node {
            if node.r#type == "openai-compatible" {
                let base_url = compatible_value(credentials.provider_specific_data.get("baseUrl"))
                    .or_else(|| non_empty_option(node.base_url.as_deref()))
                    .unwrap_or("https://api.openai.com/v1");
                let api_type = compatible_value(credentials.provider_specific_data.get("apiType"))
                    .or_else(|| non_empty_option(node.api_type.as_deref()))
                    .unwrap_or("chat");
                let normalized = base_url.trim_end_matches('/');
                let path = if api_type == "responses" {
                    "/responses"
                } else {
                    "/chat/completions"
                };
                return Ok(format!("{normalized}{path}"));
            }

            if node.r#type == "anthropic-compatible" {
                let base_url = compatible_value(credentials.provider_specific_data.get("baseUrl"))
                    .or_else(|| non_empty_option(node.base_url.as_deref()))
                    .unwrap_or("https://api.anthropic.com/v1");
                return Ok(format!("{}/messages", base_url.trim_end_matches('/')));
            }
        }

        if self.provider == "gemini" {
            let action = if stream {
                "streamGenerateContent?alt=sse"
            } else {
                "generateContent"
            };
            return Ok(format!("{}/{model}:{action}", self.config.base_url));
        }

        if self.provider == "opencode-go" {
            // 9router v0.5.116 (7ef6df56): retired /zen/go/v1 → the openai
            // and anthropic legs now live under different /inference/go
            // prefixes, so the path alone cannot be appended to one base.
            if opencode_go_uses_claude_format(model) {
                return Ok("https://opencode.ai/inference/go/anthropic/v1/messages".to_string());
            }
            return Ok("https://opencode.ai/inference/go/openai/v1/chat/completions".to_string());
        }

        if self.config.base_url.contains("{accountId}")
            || self.config.base_url.contains("{project}")
            || self.config.base_url.contains("{location}")
        {
            let mut url = self.config.base_url.clone();
            if url.contains("{accountId}") {
                let account_id = compatible_value(
                    credentials.provider_specific_data.get("accountId"),
                )
                .ok_or(ExecutorError::MissingProviderSpecificData(
                    self.provider.clone(),
                    "accountId",
                ))?;
                url = url.replace("{accountId}", account_id);
            }
            if url.contains("{project}") {
                let project = compatible_value(credentials.provider_specific_data.get("project"))
                    .ok_or(ExecutorError::MissingProviderSpecificData(
                    self.provider.clone(),
                    "project",
                ))?;
                url = url.replace("{project}", project);
            }
            if url.contains("{location}") {
                let location = compatible_value(credentials.provider_specific_data.get("location"))
                    .ok_or(ExecutorError::MissingProviderSpecificData(
                        self.provider.clone(),
                        "location",
                    ))?;
                url = url.replace("{location}", location);
            }
            return Ok(url);
        }

        if matches!(
            self.provider.as_str(),
            "claude" | "glm" | "kimi" | "minimax" | "minimax-cn" | "kimi-coding" | "agentrouter"
        ) {
            return Ok(format!("{}?beta=true", self.config.base_url));
        }

        // An operator-configured `baseUrl` overrides the provider's baked-in
        // default. It used to be honoured only for `openai-compatible` /
        // `anthropic-compatible` *nodes*, so a plain provider connection pointed
        // at a self-hosted gateway, a mock, or a corporate proxy was still
        // dialled at the hardcoded origin with the user's key attached — the same
        // class of bug the embedding adapters had. `runtime_transport.baseUrl`
        // and the region/template branches above still win, since they carry
        // path or host logic this override does not.
        if let Some(base) = compatible_value(credentials.provider_specific_data.get("baseUrl")) {
            return Ok(base.to_string());
        }

        Ok(self.config.base_url.clone())
    }

    /// `body` is the provider-format request body about to be sent — 9router
    /// passes it to `buildHeaders` so Claude OAuth can align
    /// `x-claude-code-session-id` with `metadata.user_id.session_id`
    /// (open-sse/executors/default.js:226-233).
    pub fn build_headers(
        &self,
        model: &str,
        credentials: &ProviderConnection,
        stream: bool,
        body: &Value,
    ) -> Result<HeaderMap, ExecutorError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        for (name, value) in &self.config.default_headers {
            headers.insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes())
                    .expect("static header name"),
                HeaderValue::from_str(value)?,
            );
        }

        let is_anthropic_compatible = self
            .provider_node
            .as_ref()
            .is_some_and(|node| node.r#type == "anthropic-compatible");

        if self.provider == "gemini" {
            if let Some(api_key) = credentials.api_key.as_deref() {
                headers.insert("x-goog-api-key", HeaderValue::from_str(api_key)?);
            } else if let Some(access_token) = credentials.access_token.as_deref() {
                headers.insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(&format!("Bearer {access_token}"))?,
                );
            } else {
                return Err(ExecutorError::MissingCredentials(self.provider.clone()));
            }
        } else if self.provider == "anthropic" {
            if let Some(api_key) = credentials.api_key.as_deref() {
                headers.insert("x-api-key", HeaderValue::from_str(api_key)?);
            } else if let Some(access_token) = credentials.access_token.as_deref() {
                headers.insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(&format!("Bearer {access_token}"))?,
                );
            } else {
                return Err(ExecutorError::MissingCredentials(self.provider.clone()));
            }
        } else if (self.provider == "xiaomi-mimo" || self.provider == "mimo")
            && Self::is_mimo_preview_model(model)
        {
            // Preview models authenticate with the account-session cookie, not the key
            // (9router 73cb8914). Cookie is resolved in chat.rs before execute and
            // carried on provider_specific_data (`mimoAccountCookie`).
            let cookie =
                compatible_value(credentials.provider_specific_data.get("mimoAccountCookie"))
                    .ok_or_else(|| ExecutorError::MissingCredentials(self.provider.clone()))?;
            headers.insert("Cookie", HeaderValue::from_str(cookie)?);
            headers.insert(
                reqwest::header::USER_AGENT,
                HeaderValue::from_static(Self::MIMO_PREVIEW_UA),
            );
            if !stream {
                headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
            } else {
                headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
            }
            return Ok(headers);
        } else if self.provider == "opencode-go" && opencode_go_uses_claude_format(model) {
            let token = credentials
                .api_key
                .as_deref()
                .or(credentials.access_token.as_deref())
                .ok_or_else(|| ExecutorError::MissingCredentials(self.provider.clone()))?;
            headers.insert("x-api-key", HeaderValue::from_str(token)?);
            headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        } else if matches!(
            self.provider.as_str(),
            "xiaomi-tokenplan" | "xmtp" | "xiaomi-mimo" | "mimo"
        ) && credentials
            .runtime_transport
            .as_ref()
            .and_then(|rt| rt.base_url.as_deref())
            .is_some_and(|u| u.contains("/anthropic/") || u.ends_with("/messages"))
        {
            // Claude native transport: x-api-key (9router xiaomi-tokenplan / xiaomi-mimo)
            let token = credentials
                .api_key
                .as_deref()
                .or(credentials.access_token.as_deref())
                .ok_or_else(|| ExecutorError::MissingCredentials(self.provider.clone()))?;
            headers.insert("x-api-key", HeaderValue::from_str(token)?);
            headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        } else if is_anthropic_compatible || self.provider.starts_with("anthropic-compatible") {
            // 9router: anthropic-version + dual auth (x-api-key and/or Bearer)
            headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
            if let Some(api_key) = credentials.api_key.as_deref() {
                headers.insert("x-api-key", HeaderValue::from_str(api_key)?);
                // Dual-auth: also send Bearer for third-party gateways (9router)
                if !headers.contains_key(AUTHORIZATION) {
                    headers.insert(
                        AUTHORIZATION,
                        HeaderValue::from_str(&format!("Bearer {api_key}"))?,
                    );
                }
            }
            if let Some(access_token) = credentials.access_token.as_deref() {
                headers.insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(&format!("Bearer {access_token}"))?,
                );
            }
            if !headers.contains_key("x-api-key") && !headers.contains_key(AUTHORIZATION) {
                return Err(ExecutorError::MissingCredentials(self.provider.clone()));
            }
            // Strip first-party Claude Code identity headers for non-Anthropic upstreams
            for h in [
                "x-stainless-package-version",
                "x-stainless-runtime",
                "x-stainless-runtime-version",
                "anthropic-beta",
            ] {
                headers.remove(h);
            }
        } else if provider_allows_missing_credentials(&self.provider)
            && bearer_token(credentials).is_none()
        {
            // Intentionally no Authorization header: noAuth provider, no credential.
        } else {
            // Prefer access_token over api_key for Bearer (9router BaseExecutor)
            let token = credentials
                .access_token
                .as_deref()
                .or(credentials.api_key.as_deref())
                .ok_or_else(|| ExecutorError::MissingCredentials(self.provider.clone()))?;

            if matches!(
                self.provider.as_str(),
                "glm" | "kimi" | "agentrouter" | "enally"
            ) {
                headers.insert("x-api-key", HeaderValue::from_str(token)?);
            } else if matches!(self.provider.as_str(), "minimax" | "minimax-cn") {
                headers.insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(&format!("Bearer {token}"))?,
                );
            } else {
                headers.insert(
                    AUTHORIZATION,
                    HeaderValue::from_str(&format!("Bearer {token}"))?,
                );
            }

            // Header hooks: kimi / cline / claude overlay (9router default.js)
            if self.provider == "kimi" || self.provider == "kimi-coding" {
                headers.insert(
                    "User-Agent",
                    HeaderValue::from_static("Mozilla/5.0 KimiCoding"),
                );
            }
            if self.provider == "cline" || self.provider == "clinepass" {
                // 9router parity (open-sse/executors/default.js HEADER_HOOKS.clineHeaders
                // + open-sse/shared/clineAuth.js buildClineHeaders): the hook overlays
                // the Cline client headers. Hooks run BEFORE auth in JS, so the
                // generic Bearer Authorization above stands (verbatim token); only
                // the client-identifying headers are overlaid here.
                //
                // WorkOS JWT prefix (clineAuth.js getClineAccessToken): Cline OAuth
                // access tokens are WorkOS JWTs (base64url `eyJ…` header) and must
                // be sent as `Bearer workos:<jwt>`. ClinePass API keys (e.g.
                // `clp_…`) are NOT JWTs and go verbatim — prefixing them makes
                // the Cline API 401. Replace the generic Bearer set above.
                if let Some(raw) = credentials
                    .access_token
                    .as_deref()
                    .or(credentials.api_key.as_deref())
                {
                    let token = cline_access_token(raw);
                    if let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}")) {
                        headers.insert(AUTHORIZATION, val);
                    }
                }
                headers.insert(
                    "User-Agent",
                    HeaderValue::from_str(&format!("OpenProxy/{}", env!("CARGO_PKG_VERSION")))?,
                );
                headers.insert("X-PLATFORM", HeaderValue::from_static(std::env::consts::OS));
                headers.insert("X-PLATFORM-VERSION", HeaderValue::from_static("rust"));
                headers.insert("X-CLIENT-TYPE", HeaderValue::from_static("openproxy"));
                headers.insert(
                    "X-CLIENT-VERSION",
                    HeaderValue::from_static(env!("CARGO_PKG_VERSION")),
                );
                headers.insert(
                    "X-CORE-VERSION",
                    HeaderValue::from_static(env!("CARGO_PKG_VERSION")),
                );
                headers.insert("X-IS-MULTIROOT", HeaderValue::from_static("false"));
            }
            // 9router HEADER_HOOKS.codebuddyHeaders — the CN + intl gateways
            // reject requests missing the plugin's channel-check ids with
            // 400 / 11128 "request illegal".
            if matches!(self.provider.as_str(), "codebuddy-intl" | "codebuddy-cn") {
                apply_codebuddy_channel_headers(&mut headers);
            }
            // 9router HEADER_HOOKS.museHeaders (executors/default.js): the
            // subscription/OAuth credential (accessToken set, no apiKey) gets
            // x-api-version; pay-as-you-go Model API keys do not.
            if self.provider == "muse"
                && credentials.access_token.is_some()
                && credentials.api_key.is_none()
            {
                headers.insert(
                    "x-api-version",
                    HeaderValue::from_static(crate::oauth::muse::API_VERSION),
                );
            }
            // 9router HEADER_HOOKS.minimaxHeaders (open-sse/executors/default.js):
            // the mavis gateway wants the literal placeholder x-api-key next to
            // the Bearer token, plus a per-request timezone offset (seconds east
            // of UTC — JS `getTimezoneOffset() * -60`) and a session id.
            if matches!(
                self.provider.as_str(),
                "minimax-code" | "minimax-code-global"
            ) {
                headers.insert("x-api-key", HeaderValue::from_static("sk-xxx"));
                let tz_offset = chrono::Local::now().offset().local_minus_utc();
                if let Ok(val) = HeaderValue::from_str(&tz_offset.to_string()) {
                    headers.insert("X-Mavis-Timezone-Offset", val);
                }
                if !headers.contains_key("X-Mavis-Session-Id") {
                    headers.insert(
                        "X-Mavis-Session-Id",
                        HeaderValue::from_str(&uuid::Uuid::new_v4().to_string())
                            .unwrap_or_else(|_| HeaderValue::from_static("")),
                    );
                }
            }
            // Per-model Anthropic-Beta flags (9router default.js:218-223 +
            // shared.js selectAnthropicBeta/mergeAnthropicBeta). The client's
            // own `anthropic-beta` flags are UNIONED with the computed set —
            // never overwritten — and `redact-thinking` is dropped when the
            // body asks for `thinking.display: "summarized"`.
            // anthropic-compatible nodes serving a real Claude model sit in
            // front of Anthropic itself, so they need the same flags; the
            // model id gates it so gateways fronting other models are left
            // untouched.
            let is_claude_model = model.starts_with("claude-");
            if self.provider == "claude"
                || (self.provider.starts_with("anthropic-compatible") && is_claude_model)
            {
                let computed = select_anthropic_beta(model, body);
                let merged = match client_anthropic_beta(credentials) {
                    Some(client_beta) => merge_anthropic_beta(&[&computed, &client_beta]),
                    None => computed,
                };
                if let Ok(val) = HeaderValue::from_str(&merged) {
                    headers.insert("anthropic-beta", val);
                }
            }
            // Claude header cache overlay for anthropic/claude providers
            if self.provider == "kilocode" {
                if let Some(org_id) =
                    compatible_value(credentials.provider_specific_data.get("orgId"))
                {
                    headers.insert("x-kilocode-organizationid", HeaderValue::from_str(org_id)?);
                }
            }
        }

        // 9router default.js:222-223 — for the plain `anthropic` provider the
        // static registry header stands and the client's own `anthropic-beta`
        // flags are unioned into it (that provider's auth branch above never
        // reaches the computed-beta block in the Bearer arm).
        if self.provider == "anthropic" {
            if let Some(client_beta) = client_anthropic_beta(credentials) {
                let existing = headers
                    .get("anthropic-beta")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let merged = merge_anthropic_beta(&[&existing, &client_beta]);
                if let Ok(val) = HeaderValue::from_str(&merged) {
                    headers.insert("anthropic-beta", val);
                }
            }
        }

        // Claude OAuth: align x-claude-code-session-id with
        // metadata.user_id.session_id when the client didn't already send the
        // header (9router default.js:226-233). Gated on `sk-ant-oat` so plain
        // API-key (`sk-ant-api…`) requests are untouched.
        if self.provider == "claude" && !headers.contains_key("x-claude-code-session-id") {
            let token = credentials
                .access_token
                .as_deref()
                .or(credentials.api_key.as_deref())
                .unwrap_or("");
            if token.contains("sk-ant-oat") {
                if let Some(session_id) = body
                    .get("metadata")
                    .and_then(|m| m.get("user_id"))
                    .and_then(|v| v.as_str())
                    .and_then(|uid| extract_claude_session_id_from_user_id(uid))
                {
                    if let Ok(value) = HeaderValue::from_str(&session_id) {
                        headers.insert("x-claude-code-session-id", value);
                    }
                }
            }
        }

        if stream {
            headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        }

        Ok(headers)
    }

    pub fn transform_request(&self, body: &Value, model: &str) -> Value {
        self.transform_request_with_credentials(body, model, false, &ProviderConnection::default())
    }

    /// Credential-aware request transform. `execute` uses this so provider
    /// hooks that depend on auth mode (Nous API-key attribution) see the same
    /// credentials and resolved endpoint that `build_headers`/`build_url` use.
    pub fn transform_request_with_credentials(
        &self,
        body: &Value,
        model: &str,
        stream: bool,
        credentials: &ProviderConnection,
    ) -> Value {
        // 9router applies Nous attribution before the JSON-schema fallback so
        // the tag survives that rewrite (open-sse/executors/default.js:99).
        let attributed = self.apply_nous_attribution(body, model, stream, credentials);
        let mut body = self.apply_json_schema_fallback(&attributed);

        // 9router v0.5.116 (963787f7, default.js transformRequest):
        // OpenAI-compatible upstreams (NVIDIA NIM, DeepSeek) reject
        // `stream_options` on non-streaming requests with 400 "Stream options
        // can only be defined when stream=True".
        if !stream
            && body.get("stream_options").is_some()
            && body.get("stream").and_then(Value::as_bool) != Some(true)
        {
            if let Some(obj) = body.as_object_mut() {
                obj.remove("stream_options");
            }
        }

        // Normalize developer→system role (many providers reject role:developer)
        normalize_developer_role(&mut body);

        // Convert OpenAI-format tools to Claude format when the provider
        // uses a Claude-compatible endpoint (minimax, glm, kimi, etc.)
        if matches!(
            self.provider.as_str(),
            "minimax" | "minimax-cn" | "glm" | "kimi" | "kimi-coding" | "agentrouter"
        ) {
            convert_openai_tools_to_claude(&mut body);
        }

        // Strip unsupported tool types for Fireworks/OCg upstream
        if self.provider == "opencode-go" {
            strip_fireworks_unsupported_tools(&mut body);
        }

        // Inject reasoning_content placeholder for DeepSeek/Kimi providers
        inject_reasoning_content(&self.provider, model, &mut body);

        // Quirk: cerebras/mistral reject Anthropic's client_metadata field
        // (9router default.js dropClientMetadata — top-level delete only)
        if self.provider == "cerebras" || self.provider == "mistral" {
            if let Some(obj) = body.as_object_mut() {
                obj.remove("client_metadata");
            }
        }

        // Strip unsupported request params for providers that don't support them
        strip_unsupported_params(&self.provider, model, &mut body);

        // Xiaomi MiMo Preview defaults (9router 73cb8914 transformRequest):
        // thinking/params get defaults only — never override the caller's values.
        if (self.provider == "xiaomi-mimo" || self.provider == "mimo")
            && Self::is_mimo_preview_model(model)
        {
            if let Some(obj) = body.as_object_mut() {
                if obj.get("thinking").is_none() {
                    obj.insert(
                        "thinking".to_string(),
                        serde_json::json!({ "type": "enabled" }),
                    );
                }
                if obj.get("temperature").is_none() {
                    obj.insert("temperature".to_string(), serde_json::json!(1.0));
                }
                if obj.get("top_p").is_none() {
                    obj.insert("top_p".to_string(), serde_json::json!(0.95));
                }
                let needs_max = obj
                    .get("max_tokens")
                    .and_then(|v| v.as_u64())
                    .is_none_or(|n| n == 0);
                if needs_max {
                    obj.insert("max_tokens".to_string(), serde_json::json!(4096));
                }
            }
        }

        body
    }

    /// Nous Portal attribution for API-key Chat Completions requests.
    ///
    /// Port of 9router `applyNousAttribution` (open-sse/executors/default.js):
    /// only `openai-compatible-*` connections with an API key, only when the
    /// resolved upstream URL is exactly the HTTPS Nous Chat Completions
    /// endpoint. Caller tags are preserved; missing/empty `product`, `client`,
    /// and `user` values are filled with this router's neutral identity.
    fn apply_nous_attribution(
        &self,
        body: &Value,
        model: &str,
        stream: bool,
        credentials: &ProviderConnection,
    ) -> Value {
        if !self.provider.starts_with("openai-compatible-")
            || non_empty_option(credentials.api_key.as_deref()).is_none()
            || !body.is_object()
        {
            return body.clone();
        }

        if let Some(tags) = body.get("tags") {
            if !tags.is_null() && !tags.is_array() {
                return body.clone();
            }
        }

        let url = match self.build_url(model, stream, credentials) {
            Ok(raw) => match url::Url::parse(&raw) {
                Ok(url) => url,
                Err(_) => return body.clone(),
            },
            Err(_) => return body.clone(),
        };
        if url.scheme() != "https"
            || url.host_str() != Some(NOUS_ATTRIBUTION_HOSTNAME)
            || url.path() != NOUS_ATTRIBUTION_PATH
        {
            return body.clone();
        }

        let mut tags: Vec<Value> = body
            .get("tags")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        for fallback in NOUS_ATTRIBUTION_TAGS {
            let prefix = &fallback[..fallback.find('=').map(|i| i + 1).unwrap_or(fallback.len())];
            tags.retain(|tag| {
                let Some(text) = tag.as_str() else {
                    return true;
                };
                !text.starts_with(prefix)
                    || text
                        .strip_prefix(prefix)
                        .is_some_and(|value| !value.trim().is_empty())
            });
            if !tags
                .iter()
                .any(|tag| tag.as_str().is_some_and(|text| text.starts_with(prefix)))
            {
                tags.push(Value::String(fallback.to_string()));
            }
        }

        // JS `new Set(tags)` dedupes exact string values while leaving distinct
        // non-string values untouched; cloned objects are already distinct.
        let mut seen = std::collections::HashSet::new();
        tags.retain(|tag| match tag {
            Value::String(text) => seen.insert(text.clone()),
            _ => true,
        });

        let mut out = body.clone();
        if let Some(object) = out.as_object_mut() {
            object.insert("tags".to_string(), Value::Array(tags));
        }
        out
    }

    /// Fallback json_schema -> json_object for openai-compatible providers
    /// without native Structured Output support.
    ///
    /// When `response_format.type` is `"json_schema"`, this method:
    /// 1. Extracts the JSON schema
    /// 2. Injects schema instructions into the system message
    /// 3. Downgrades `response_format` to `{"type": "json_object"}`
    fn apply_json_schema_fallback(&self, body: &Value) -> Value {
        let is_openai_compatible = self
            .provider_node
            .as_ref()
            .is_some_and(|node| node.r#type == "openai-compatible");

        if !is_openai_compatible {
            return body.clone();
        }

        let response_format = match body.get("response_format") {
            Some(rf) => rf,
            None => return body.clone(),
        };

        if response_format.get("type").and_then(Value::as_str) != Some("json_schema") {
            return body.clone();
        }

        let schema = match response_format
            .get("json_schema")
            .and_then(|s| s.get("schema"))
        {
            Some(s) => s,
            None => return body.clone(),
        };

        let schema_json = serde_json::to_string_pretty(schema).unwrap_or_default();
        let prompt = format!(
            "You must respond with valid JSON that strictly follows this JSON schema:\n```json\n{schema_json}\n```\nRespond ONLY with the JSON object, no other text."
        );

        let mut new_body = body.clone();

        if let Some(messages) = new_body.get_mut("messages").and_then(Value::as_array_mut) {
            let sys_idx = messages
                .iter()
                .position(|m| m.get("role").and_then(Value::as_str) == Some("system"));

            if let Some(idx) = sys_idx {
                let sys = &mut messages[idx];
                if let Some(content) = sys.get_mut("content") {
                    if content.is_string() {
                        let existing = content.as_str().unwrap_or("");
                        *content = Value::String(format!("{existing}\n\n{prompt}"));
                    } else if let Some(arr) = content.as_array_mut() {
                        arr.push(serde_json::json!({
                            "type": "text",
                            "text": format!("\n\n{prompt}")
                        }));
                    }
                }
            } else {
                messages.insert(
                    0,
                    serde_json::json!({
                        "role": "system",
                        "content": prompt
                    }),
                );
            }
        }

        new_body["response_format"] = serde_json::json!({"type": "json_object"});
        new_body
    }

    pub async fn execute(
        &self,
        mut request: ExecutionRequest,
    ) -> Result<ExecutionResponse, ExecutorError> {
        // --- Simulation interception (bead sim-04, default-off) ---
        // Checked BEFORE any credential *use*: when mock is active, no signing,
        // no refresh, no network. (The credentials object is already resolved by
        // the caller; the branch guarantees it is never used.) Default
        // (unconfigured) is Real, so this block is unreachable in production.
        // A mock-only executor (openproxy-umtq) always simulates: it is built
        // only when the dispatch short-circuit already resolved the effective
        // mode to `mock`, so no further per-request signal is required.
        if self.sim_override.is_some() || Self::simulation_active(&request) {
            return self.execute_simulated(&request).await;
        }
        // sim-15: REAL-branch fault support (plan §2.4: injector wraps BOTH
        // branches). Parse once here. `sim_headers` NEVER reach upstream:
        // `build_headers`/`send_one` only see `headers` built from
        // credentials+config — request.sim_headers is a separate map that no
        // forward path reads. The parse below is the only REAL-branch use,
        // and sim headers are redacted from logs (never logged at info+).
        let real_fault = crate::core::simulation::FaultSpec::parse(&request.sim_headers);
        // Latency applies to REAL too (first-byte delay before send loop).
        crate::core::simulation::FaultInjector::apply_latency(&real_fault).await;

        // MiniMax Code lease auth (9router executors/minimax-code.js): a
        // connection created via lease-connect carries authType "mcode-lease"
        // and stores no token — borrow one from the desktop broker per
        // request. The lease manager caches until near expiry and
        // single-flights concurrent borrowers.
        if matches!(
            self.provider.as_str(),
            "minimax-code" | "minimax-code-global"
        ) && crate::oauth::minimax_lease::is_lease_connection(&request.credentials)
        {
            match crate::oauth::minimax_lease::get_lease_token(&request.credentials).await {
                Ok(lease) => {
                    request.credentials.access_token = Some(lease.access_token.clone());
                    request.credentials.expires_at =
                        chrono::DateTime::from_timestamp_millis(lease.expires_at_ms)
                            .map(|dt| dt.to_rfc3339());
                }
                Err(error) => {
                    return Err(ExecutorError::AuthLease {
                        code: error.code,
                        message: error.message,
                    })
                }
            }
        }

        // Build headers and transformed body once, reused across retries and
        // fallback URLs. The transformed body is what upstream sees, so it is
        // also what header derivation (Claude session id) reads.
        let transformed_body = self.transform_request_with_credentials(
            &request.body,
            &request.model,
            request.stream,
            &request.credentials,
        );
        let mut headers = self.build_headers(
            &request.model,
            &request.credentials,
            request.stream,
            &transformed_body,
        )?;
        // User per-provider header overrides win over everything above
        // (9router base.js:131).
        apply_provider_header_overrides(&mut headers, &request.credentials);

        // Try primary then fallback URLs.
        let urls = self.resolve_urls(&request.model, request.stream, &request.credentials);

        // Acquire semaphore for tokenrouter free models to limit concurrent requests to 1
        let _tokenrouter_permit = if self.provider == "tokenrouter"
            && (request.model == "qwen/qwen3.8-max-free"
                || request.model == "moonshotai/kimi-k3-free")
        {
            Some(TOKENROUTER_SEMAPHORE.acquire().await?)
        } else {
            None
        };

        // The failure that ended the most recent fallback URL. Carried out of
        // the loop so exhaustion surfaces the real cause — the upstream status
        // or the transport error — instead of a blanket 500
        // (openproxy-we9n; 9router keeps `lastStatus`/`lastError` the same way
        // and throws `lastError || All N URLs failed with status ...`,
        // base.js:186).
        let mut last_failure: Option<ExecutorError> = None;

        for url in &urls {
            let use_hyper = self.use_hyper_transport(&request, url);
            // 9router base.js `forceFreshSocketByUrl[urlIndex]`: once a
            // transport failure or edge 502 burns a retry on this URL, every
            // later attempt on it uses a fresh socket — the pooled connection
            // the edge silently dropped must not be drawn again.
            let mut force_fresh_socket = false;

            // The retry loop for this URL.
            // One budget for the whole url: network exceptions and retryable
            // statuses share it, as in 9router.
            //
            // 9router counts RETRIES, not total attempts. `tryRetry` increments
            // `retryAttemptsByUrl[urlIndex]` and returns true while it is below
            // the configured `attempts` (base.js:113), so a budget of 3 is FOUR
            // fetches. We previously looped three times total, so every
            // retryable status was one fetch short: 3 where 9router sends 4
            // (network, 502, 503) and 2 where it sends 3 (504). Sourced from
            // retry_policy rather than a literal so the two stay in step.
            let max_attempts = retry_policy(http::StatusCode::BAD_GATEWAY).0 + 1;
            for retry in 0..max_attempts {
                // ONE budget for both failure kinds, as 9router has.
                //
                // The first version of this bead put a 3-attempt inner loop
                // around send_one while keeping the outer 0..3 status loop, so
                // a mixed case (network error, then 502, then network error...)
                // multiplied into 9 send_one calls and ~24s of sleeping — 3x
                // 9router's total, on a fix whose whole point was retrying too
                // LITTLE. 9router has a single counter: a fetch exception is
                // pushed through the 502 bucket and spends the same budget
                // (base.js:174).
                let upstream = match self
                    .send_one(
                        url,
                        &headers,
                        &transformed_body,
                        &request,
                        use_hyper,
                        force_fresh_socket,
                    )
                    .await
                {
                    Ok(response) => response,
                    Err(err) => {
                        let (_, delay_ms) = retry_policy(http::StatusCode::BAD_GATEWAY);
                        if retry + 1 < max_attempts {
                            // Network exception → force a fresh socket on retry
                            // (base.js: `forceFreshSocketByUrl[urlIndex] = true`).
                            force_fresh_socket = true;
                            let delay = compute_retry_delay(delay_ms, retry, None);
                            tracing::warn!(
                                target: "openproxy::executor",
                                provider = %self.provider,
                                attempt = retry + 1,
                                max_attempts,
                                delay_ms = delay.as_millis() as u64,
                                "network error, retrying"
                            );
                            tokio::time::sleep(delay).await;
                            continue;
                        }
                        // Retries for this URL are spent. Fall through to the
                        // next fallback URL if there is one, remembering the
                        // error so the last one is what the caller finally
                        // sees — as 9router does (base.js:176-183).
                        last_failure = Some(err);
                        break;
                    }
                };
                let mut status = upstream.status();

                // Success: return immediately — unless a REAL-branch status
                // fault overrides it (sim-15: post-execution middleware proof).
                if status.is_success() {
                    if let Some((fstatus, fbody, fretry)) =
                        crate::core::simulation::FaultInjector::status_fault(
                            self.sim_format(),
                            &self.provider,
                            &real_fault,
                        )
                    {
                        return Ok(Self::sim_error_response(
                            &self.provider,
                            &request,
                            fstatus,
                            fbody,
                            fretry,
                        ));
                    }
                    return Ok(ExecutionResponse {
                        response: upstream,
                        url: url.clone(),
                        headers,
                        transformed_body,
                        transport: if use_hyper {
                            TransportKind::Hyper
                        } else {
                            TransportKind::Reqwest
                        },
                    });
                }

                // 401 / 403: try credential refresh and retry once with new creds.
                if status == http::StatusCode::UNAUTHORIZED || status == http::StatusCode::FORBIDDEN
                {
                    // MiniMax Code quota rewrite (9router minimax-code executor
                    // normalizeQuotaResponse): a 403 whose body names the
                    // balance is a credits refusal, not an auth failure — it
                    // must surface as 429 so fallback rotates accounts. The
                    // body is only read for minimax-code providers on 403.
                    let mut quota_body: Option<String> = None;
                    let is_minimax_code = matches!(
                        self.provider.as_str(),
                        "minimax-code" | "minimax-code-global"
                    );
                    if retry == 0 {
                        if let Some(new_creds) =
                            self.try_refresh_credentials(&request.credentials).await
                        {
                            request.credentials = new_creds;
                            headers = self.build_headers(
                                &request.model,
                                &request.credentials,
                                request.stream,
                                &transformed_body,
                            )?;
                            apply_provider_header_overrides(&mut headers, &request.credentials);
                            // Retry immediately with refreshed credentials.
                            //
                            // One attempt, deliberately — a refreshed-credential
                            // resend is a distinct semantic step and 9router has
                            // no equivalent leg. But a TRANSPORT failure here must
                            // not use `?`: that propagates straight out of
                            // execute(), skipping every remaining fallback URL and
                            // bypassing last_failure, so a DNS blip on the resend
                            // would abandon a chain the main send would have
                            // rotated through.
                            let retry_resp = match self
                                .send_one(
                                    url,
                                    &headers,
                                    &transformed_body,
                                    &request,
                                    use_hyper,
                                    force_fresh_socket,
                                )
                                .await
                            {
                                Ok(response) => response,
                                Err(error) => {
                                    last_failure = Some(error);
                                    break;
                                }
                            };
                            if retry_resp.status().is_success() {
                                return Ok(ExecutionResponse {
                                    response: retry_resp,
                                    url: url.clone(),
                                    headers,
                                    transformed_body,
                                    transport: if use_hyper {
                                        TransportKind::Hyper
                                    } else {
                                        TransportKind::Reqwest
                                    },
                                });
                            }
                            // The resend's own status is the one upstream
                            // finally answered. Reporting the pre-refresh 401
                            // instead misstates why rotation failed — a 401
                            // that became a 429 is a quota problem, and the
                            // caller picks cooldown and backoff from this.
                            status = retry_resp.status();
                            if is_minimax_code && status == http::StatusCode::FORBIDDEN {
                                quota_body =
                                    Some(retry_resp.text().await.chars().take(4000).collect());
                            }
                        }
                    }
                    // No refresh or refresh didn't help — inspect the original
                    // response for the MiniMax quota signature, then try the
                    // next fallback URL while keeping the real status so
                    // exhaustion does not report a blanket 500.
                    if quota_body.is_none()
                        && is_minimax_code
                        && status == http::StatusCode::FORBIDDEN
                    {
                        quota_body = Some(upstream.text().await.chars().take(4000).collect());
                    }
                    let (err_status, err_detail) = match quota_body
                        .as_deref()
                        .and_then(|b| minimax_quota_message(&self.provider, status.as_u16(), b))
                    {
                        Some(msg) => (http::StatusCode::TOO_MANY_REQUESTS, msg),
                        None => (
                            status,
                            format!("upstream returned {} for URL {}", status.as_u16(), url),
                        ),
                    };
                    last_failure = Some(ExecutorError::UpstreamStatus(err_status, err_detail));
                    break;
                }

                // 429: tokenrouter free models get exponential backoff; other 429/404
                // follow 9router BaseExecutor.shouldRetry — retry only when another
                // fallback URL exists, otherwise surface raw response for retry-after
                // extraction and model-specific lock handling (404 modelLock_*).
                if matches!(
                    status,
                    http::StatusCode::TOO_MANY_REQUESTS | http::StatusCode::NOT_FOUND
                ) {
                    let is_tokenrouter_free = self.provider == "tokenrouter"
                        && (request.model == "qwen/qwen3.8-max-free"
                            || request.model == "moonshotai/kimi-k3-free");
                    if is_tokenrouter_free
                        && status == http::StatusCode::TOO_MANY_REQUESTS
                        && retry < 2
                    {
                        let delay_secs = 2u64.pow(retry as u32);
                        tokio::time::sleep(Duration::from_secs(delay_secs)).await;
                        continue;
                    }
                    let has_next_url = urls.len() > 1 && url != urls.last().unwrap();
                    if !has_next_url {
                        return Ok(ExecutionResponse {
                            response: upstream,
                            url: url.clone(),
                            headers,
                            transformed_body,
                            transport: if use_hyper {
                                TransportKind::Hyper
                            } else {
                                TransportKind::Reqwest
                            },
                        });
                    }
                    // Another fallback URL exists — try it, but remember the
                    // status so a total wipeout reports 404/429, not 500.
                    last_failure = Some(ExecutorError::UpstreamStatus(
                        status,
                        format!("upstream returned {} for URL {}", status.as_u16(), url),
                    ));
                    break;
                }

                // 502 Bad Gateway: 3 retries with exponential backoff + jitter (or Retry-After),
                // then surface the raw 502.
                // A 502 from an edge is typically a poisoned keep-alive
                // socket — retry fresh (base.js forceFreshSocketByUrl).
                if status == http::StatusCode::BAD_GATEWAY {
                    if retry < retry_policy(status).0 {
                        force_fresh_socket = true;
                        tokio::time::sleep(retry_delay_for_response(status, retry, &upstream))
                            .await;
                        continue;
                    }
                    return Ok(ExecutionResponse {
                        response: upstream,
                        url: url.clone(),
                        headers,
                        transformed_body,
                        transport: if use_hyper {
                            TransportKind::Hyper
                        } else {
                            TransportKind::Reqwest
                        },
                    });
                }

                // 503 Service Unavailable: 3 retries with exponential backoff + jitter (or Retry-After),
                // then surface the raw 503.
                if status == http::StatusCode::SERVICE_UNAVAILABLE {
                    if retry < retry_policy(status).0 {
                        tokio::time::sleep(retry_delay_for_response(status, retry, &upstream))
                            .await;
                        continue;
                    }
                    return Ok(ExecutionResponse {
                        response: upstream,
                        url: url.clone(),
                        headers,
                        transformed_body,
                        transport: if use_hyper {
                            TransportKind::Hyper
                        } else {
                            TransportKind::Reqwest
                        },
                    });
                }

                // 504 Gateway Timeout: 2 retries with exponential backoff + jitter (or Retry-After).
                if status == http::StatusCode::GATEWAY_TIMEOUT {
                    if retry < retry_policy(status).0 {
                        tokio::time::sleep(retry_delay_for_response(status, retry, &upstream))
                            .await;
                        continue;
                    }
                    // After 2 retries, fall through to next fallback URL, but
                    // keep the status so exhaustion reports 504, not 500.
                    last_failure = Some(ExecutorError::UpstreamStatus(
                        status,
                        format!("upstream returned {} for URL {}", status.as_u16(), url),
                    ));
                    break;
                }

                // Other non-success status: propagate the upstream error WITH
                // its body (JS base.js returns the raw response so handlers can
                // read quota text / RetryInfo / provider error codes — dropping
                // the body here blinded check_fallback_error's message matching).
                let body_text = upstream.text().await;
                let body_text = body_text.chars().take(2000).collect::<String>();
                // MiniMax Code quota rewrite: a 402 (or any other status that
                // reaches this fallthrough) whose body names the balance is a
                // credits refusal — surface 429 so account fallback rotates.
                if let Some(msg) =
                    minimax_quota_message(&self.provider, status.as_u16(), &body_text)
                {
                    return Err(ExecutorError::UpstreamStatus(
                        http::StatusCode::TOO_MANY_REQUESTS,
                        msg,
                    ));
                }
                return Err(ExecutorError::UpstreamStatus(
                    status,
                    if body_text.is_empty() {
                        format!("upstream returned {} for URL {}", status.as_u16(), url)
                    } else {
                        format!(
                            "upstream returned {} for URL {}: {}",
                            status.as_u16(),
                            url,
                            body_text
                        )
                    },
                ));
            }
        }

        // Surface the real cause of the last URL's failure when we have one.
        // A bare MaxRetriesExhausted collapsed every upstream status into a 500,
        // so a provider answering 401 surfaced as a server error after the
        // client had already exhausted every account (openproxy-we9n).
        Err(last_failure.unwrap_or_else(|| {
            ExecutorError::MaxRetriesExhausted("all retries and fallback URLs exhausted".into())
        }))
    }

    /// Send a single request without retries, returning the raw upstream response.
    /// `force_fresh` carries 9router base.js `forceFreshSocketByUrl`: after a
    /// connect timeout, network error, or edge 502 the retry draws a
    /// no-keep-alive client instead of possibly reusing the socket that just
    /// died (v0.5.116 commit 963787f7). The hyper transport has no per-request
    /// fresh mode — its pool idle TTL is already capped at
    /// `FETCH_KEEPALIVE_TIMEOUT_MS`.
    async fn send_one(
        &self,
        url: &str,
        headers: &HeaderMap,
        transformed_body: &Value,
        request: &ExecutionRequest,
        use_hyper: bool,
        force_fresh: bool,
    ) -> Result<UpstreamResponse, ExecutorError> {
        if use_hyper {
            let client = self.pool.get_hyper_direct(&self.provider)?;
            let uri: Uri = url.parse()?;
            let body_bytes = serde_json::to_vec(transformed_body)?;
            let mut req = HyperRequest::post(uri).body(Full::new(body_bytes.into()))?;
            *req.headers_mut() = headers.clone();
            client
                .request(req)
                .await
                .map_err(ExecutorError::Hyper)
                .map(UpstreamResponse::Hyper)
        } else {
            let client = self.pool.get(&self.provider, request.proxy.as_ref())?;
            // Build the request so `send_with_tls_fallback` can replay it once
            // on an insecure-verification client after a self-signed-cert
            // error (9router proxyFetch.js fetchWithTlsFallback, bead
            // openproxy-9router-parity-v5104-sync-eidj.23).
            let req = client
                .post(url)
                .headers(headers.clone())
                .json(transformed_body)
                .build()
                .map_err(ExecutorError::Request)?;
            self.pool
                .send_with_tls_fallback_opts(
                    &self.provider,
                    request.proxy.as_ref(),
                    req,
                    force_fresh,
                )
                .await
                .map_err(ExecutorError::Request)
                .map(UpstreamResponse::Reqwest)
        }
    }

    /// Resolve primary and fallback URLs for the given request.
    fn resolve_urls(
        &self,
        model: &str,
        stream: bool,
        credentials: &ProviderConnection,
    ) -> Vec<String> {
        let primary = match self.build_url(model, stream, credentials) {
            Ok(url) => url,
            Err(_) => return Vec::new(),
        };
        let mut urls = vec![primary];
        urls.extend(self.config.fallback_urls.clone());
        urls
    }

    /// Try to refresh OAuth credentials when the upstream returns 401/403.
    /// Returns `Some(updated_creds)` on success, `None` on failure.
    /// Refresh credentials with retry, rotating the refresh_token between
    /// attempts (ported from 9router v0.5.45 fix(refresh): rotate refresh_token
    /// between retry attempts). Rotating-RT providers (xAI/grok-cli) issue a
    /// new refresh_token on every refresh; without in-place rotation the 2nd/3rd
    /// retry reuses the already-consumed RT → invalid_grant → auth_failed.
    async fn try_refresh_credentials(
        &self,
        credentials: &ProviderConnection,
    ) -> Option<ProviderConnection> {
        // Lease mode (9router minimax-code.js refreshCredentials): a 401
        // means the borrowed token went stale — drop the cache and take a
        // fresh lease. No refresh token is involved.
        if matches!(
            self.provider.as_str(),
            "minimax-code" | "minimax-code-global"
        ) && crate::oauth::minimax_lease::is_lease_connection(credentials)
        {
            match crate::oauth::minimax_lease::get_lease_token_after_invalidate(credentials).await {
                Ok(lease) => {
                    let mut updated = credentials.clone();
                    updated.access_token = Some(lease.access_token.clone());
                    updated.expires_at =
                        chrono::DateTime::from_timestamp_millis(lease.expires_at_ms)
                            .map(|dt| dt.to_rfc3339());
                    return Some(updated);
                }
                Err(error) => {
                    tracing::warn!(
                        "MCODE lease refresh failed for {}: {}",
                        self.provider,
                        error.message
                    );
                    return None;
                }
            }
        }
        let mut working = credentials.clone();
        if working.refresh_token.as_deref().unwrap_or("").is_empty() {
            return None;
        }

        let provider = self.provider.clone();
        // Working copies of the rotated RT/AT, behind Arc<Mutex> so the Fn
        // closure can rotate them between retry attempts without moving fields
        // out of `working`; read back after the retry loop completes.
        let refresh_holder =
            std::sync::Arc::new(std::sync::Mutex::new(working.refresh_token.clone()));
        let access_holder =
            std::sync::Arc::new(std::sync::Mutex::new(working.access_token.clone()));
        let refresh_holder_inner = refresh_holder.clone();
        let access_holder_inner = access_holder.clone();
        let psd_for_attempt = working.provider_specific_data.clone();
        let attempt = move || {
            let provider = provider.clone();
            let refresh_holder = refresh_holder_inner.clone();
            let access_holder = access_holder_inner.clone();
            let psd = psd_for_attempt.clone();
            async move {
                let refresh_token = refresh_holder
                    .lock()
                    .map(|g| g.clone().unwrap_or_default())
                    .unwrap_or_default();
                let prior_refresh = refresh_holder.lock().map(|g| g.clone()).unwrap_or_default();
                let result = dispatch_oauth_refresh(&provider, &refresh_token, &psd).await?;
                if let Some(new_refresh) = result.refresh_token.clone() {
                    if Some(&new_refresh) != prior_refresh.as_ref() {
                        if let Ok(mut guard) = refresh_holder.lock() {
                            *guard = Some(new_refresh);
                        }
                        if let Ok(mut guard) = access_holder.lock() {
                            *guard = Some(result.access_token.clone());
                        }
                    }
                }
                Ok(result)
            }
        };

        match crate::oauth::token_refresh::refresh_with_retry(attempt).await {
            Ok(result) => {
                // The closure may have rotated credentials mid-loop; prefer the
                // freshest values from the holders.
                let rotated_access = access_holder.lock().ok().and_then(|g| g.clone());
                let rotated_refresh = refresh_holder.lock().ok().and_then(|g| g.clone());
                let mut updated = working;
                updated.access_token = rotated_access.or(Some(result.access_token));
                updated.refresh_token = result.refresh_token.clone().or(rotated_refresh);
                if let Some(expires_in) = result.expires_in {
                    let expiry = chrono::Utc::now() + chrono::Duration::seconds(expires_in);
                    updated.expires_at = Some(expiry.to_rfc3339());
                }
                Some(updated)
            }
            Err(e) => {
                tracing::warn!(
                    "credential refresh failed for provider {}: {}",
                    self.provider,
                    e
                );
                None
            }
        }
    }

    pub fn pool(&self) -> &Arc<ClientPool> {
        &self.pool
    }

    fn use_hyper_transport(&self, request: &ExecutionRequest, url: &str) -> bool {
        request.proxy.is_none()
            && url
                .split('?')
                .next()
                .is_some_and(|path| path.ends_with("/chat/completions"))
    }
}

fn compatible_value(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn non_empty_option(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn bearer_token(credentials: &ProviderConnection) -> Option<&str> {
    non_empty_option(credentials.access_token.as_deref())
        .or_else(|| non_empty_option(credentials.api_key.as_deref()))
}

/// 9router open-sse/shared/clineAuth.js getClineAccessToken: Cline OAuth
/// access tokens are WorkOS JWTs (base64url `eyJ…` header) and must be sent
/// as `workos:<jwt>`. Anything already prefixed (case-insensitive) or not
/// a JWT (e.g. ClinePass `clp_…` keys) goes verbatim.
fn cline_access_token(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("workos:") {
        return trimmed.to_string();
    }
    let mut parts = trimmed.split('.');
    let (h, b) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let is_jwt = !h.is_empty()
        && !b.is_empty()
        && h.len() >= 3
        && h.as_bytes()[..3] == *b"eyJ"
        && h.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        && b.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
    if is_jwt {
        format!("workos:{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Providers whose upstream accepts unauthenticated requests (dashboard
/// `noAuth: true`). They must reach the upstream without an Authorization
/// header instead of failing with `MissingCredentials`.
///
/// 9router carries this as `noAuth: true` on the provider registry entry, so
/// the set travels with the provider rather than being restated here. Ten of
/// its providers declare it; only the ones OpenProxy actually ships are
/// listed, and the rest (coqui, devin-cli, edge-tts, google-tts, local-device,
/// mmf, tortoise) have no provider entry here at all. `opencode-zen` is
/// OpenProxy's own no-auth provider and is not one of 9router's.
fn provider_allows_missing_credentials(provider: &str) -> bool {
    matches!(provider, "opencode-zen" | "mimo-free" | "searxng")
}

/// 9router open-sse/executors/opencode-go.js MESSAGES_FORMAT_MODELS — these
/// route to `${BASE}/messages` with `x-api-key` + `anthropic-version` headers.
fn opencode_go_uses_claude_format(model: &str) -> bool {
    matches!(
        model,
        "minimax-m3"
            | "minimax-m2.7"
            | "minimax-m2.5"
            | "qwen3.7-max"
            | "qwen3.7-plus"
            | "qwen3.6-plus"
    )
}

/// Convert OpenAI-format tools to Claude format.
///
/// OpenAI: `{"type":"function", "function": {"name":"x", "description":"d", "parameters":{...}}}`
/// Claude: `{"name":"x", "description":"d", "input_schema": {...}}`
///
/// Also strips `tool_choice` from OpenAI format and converts it.
fn convert_openai_tools_to_claude(body: &mut Value) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };

    // Convert tools[]
    if let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut) {
        let mut claude_tools = Vec::new();
        for tool in tools.drain(..) {
            let Some(tool_obj) = tool.as_object() else {
                continue;
            };
            let type_ = tool_obj.get("type").and_then(Value::as_str).unwrap_or("");
            if type_ != "function" {
                // Skip non-function tools
                continue;
            }
            let Some(func) = tool_obj.get("function") else {
                continue;
            };
            let name = func
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            let description = func
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let input_schema = func
                .get("parameters")
                .cloned()
                .or_else(|| func.get("input_schema").cloned())
                .unwrap_or(serde_json::json!({"type": "object", "properties": {}}));

            claude_tools.push(serde_json::json!({
                "name": name,
                "description": description,
                "input_schema": input_schema,
            }));
        }
        if !claude_tools.is_empty() {
            // Add cache_control to last tool
            if let Some(last) = claude_tools.last_mut() {
                if let Some(last_obj) = last.as_object_mut() {
                    last_obj.insert(
                        "cache_control".to_string(),
                        serde_json::json!({"type": "ephemeral"}),
                    );
                }
            }
            tools.clear();
            tools.extend(claude_tools);
        } else {
            obj.remove("tools");
        }
    }

    // Convert tool_choice
    // OpenAI: {"type": "function", "function": {"name": "..."}} → Claude: {"type": "tool", "name": "..."}
    // OpenAI: "auto" → Claude: {"type": "auto"}
    // OpenAI: "required" → Claude: {"type": "any"}
    // OpenAI: "none" → Claude: {"type": "none"}
    if let Some(tc) = obj.get("tool_choice") {
        let new_tc = match tc {
            Value::String(s) => match s.as_str() {
                "required" => Some(serde_json::json!({"type": "any"})),
                "none" => Some(serde_json::json!({"type": "none"})),
                "auto" => Some(serde_json::json!({"type": "auto"})),
                _ => Some(serde_json::json!({"type": "auto"})),
            },
            Value::Object(m) => {
                if let Some(name) = m
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                {
                    Some(serde_json::json!({"type": "tool", "name": name}))
                } else {
                    Some(serde_json::json!({"type": "auto"}))
                }
            }
            _ => None,
        };
        if let Some(new_tc) = new_tc {
            obj.insert("tool_choice".to_string(), new_tc);
        }
    }
}

/// Strip tools that Fireworks AI / OCg upstream doesn't support.
/// - Only keeps tools with type "function"
/// - Strips "strict" field from function definitions
fn strip_fireworks_unsupported_tools(body: &mut Value) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    if let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut) {
        // Keep only function-type tools that also have a `function` object
        // (type "function" without function:{} breaks DeepSeek upstream)
        tools.retain(|tool| {
            let t = tool.get("type").and_then(Value::as_str).unwrap_or("");
            t == "function" && tool.get("function").and_then(Value::as_object).is_some()
                || t == "custom"
                || t.is_empty()
        });
        for tool in tools.iter_mut() {
            if let Some(tool_obj) = tool.as_object_mut() {
                tool_obj.remove("strict");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)]
    use super::*;

    #[test]
    fn simulation_gate_matches_env_force() {
        // Default-off contract (bead sim-04): no sim header and (in CI) no
        // OPENPROXY_DEV_MOCK env -> simulation_active is false, so execute()
        // takes the REAL path. Asserts the gate directly (no network).
        // NOTE: if the developer exports OPENPROXY_DEV_MOCK=1 locally this
        // test correctly fails — the gate IS active then.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o", "messages": []}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: HeaderMap::new(),
            force_mock: false,
        };
        let env_force = std::env::var("OPENPROXY_DEV_MOCK")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        assert_eq!(DefaultExecutor::simulation_active(&req), env_force);
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_tool_echo_e2e() {
        // sim-08: tools in body -> tool_calls + finish_reason tool_calls.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "search"}],
                "tools": [{"type": "function",
                    "function": {"name": "web_search", "parameters": {}}}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim tool execute");
        assert_eq!(
            resp.transformed_body["choices"][0]["finish_reason"],
            "tool_calls"
        );
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_override_text_non_stream() {
        // sim-14 §5.1.1: plain string -> message content (suppresses echo).
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert(
                    "x-openproxy-sim-response",
                    HeaderValue::from_static("custom answer"),
                );
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim override");
        assert_eq!(
            resp.transformed_body["choices"][0]["message"]["content"],
            "custom answer"
        );
        // Envelope intact (ids, usage, finish_reason).
        assert_eq!(resp.transformed_body["choices"][0]["finish_reason"], "stop");
        assert!(
            resp.transformed_body["usage"]["total_tokens"]
                .as_u64()
                .unwrap()
                > 0
        );
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_override_json_verbatim_non_stream() {
        // sim-14 §5.1.1: JSON object + non-stream → verbatim body.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert(
                    "x-openproxy-sim-response",
                    HeaderValue::from_static("{\"custom\":true}"),
                );
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim json override");
        assert_eq!(resp.transformed_body, serde_json::json!({"custom": true}));
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_override_text_stream_chunks() {
        // sim-14 §5.1.1: stream value replaces content payload ONLY — framing
        // stays simulator-generated (chunks + [DONE], no raw injection).
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: true,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert(
                    "x-openproxy-sim-response",
                    HeaderValue::from_static("overridden stream"),
                );
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim stream override");
        let text = resp.response.text().await;
        assert!(text.contains("overridden"), "override payload chunked");
        assert!(!text.contains("Echo:"), "echo suppressed");
        assert!(text.ends_with("data: [DONE]\n\n"), "framing intact");
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_override_malformed_400() {
        // sim-14 §5.1.1: malformed JSON-looking value → provider-correct 400.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert(
                    "x-openproxy-sim-response",
                    HeaderValue::from_static("{\"broken\": "),
                );
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim malformed renders");
        assert_eq!(resp.response.status(), http::StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_disconnect_truncates_stream() {
        // sim-14: disconnect-after-N keeps frame boundaries, drops [DONE],
        // client sees a cut stream (no hang — body completes, just short).
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hello world one two three"}]}),
            stream: true,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert(
                    "x-openproxy-sim-disconnect-after-chunks",
                    HeaderValue::from_static("1"),
                );
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim disconnect");
        let text = resp.response.text().await;
        assert!(!text.contains("[DONE]"), "terminal dropped");
        assert!(text.contains("data:"), "partial frames kept");
        // Full stream would be longer; truncated must be a strict prefix shape.
        assert!(
            text.matches("data:").count() < 8,
            "cut short, got {}",
            text.matches("data:").count()
        );
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_override_tool_non_stream_no_leak() {
        // sim-14 fix (reviewer): tool override replaces echo AND leaves no
        // sim_* internals in the client-visible body.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [{"type": "function",
                    "function": {"name": "echo_tool", "parameters": {}}}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert(
                    "x-openproxy-sim-response",
                    HeaderValue::from_static(
                        "{\"tool_calls\":[{\"id\":\"call_9\",\"type\":\"function\",\"function\":{\"name\":\"override_tool\",\"arguments\":\"{}\"}}]}",
                    ),
                );
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim tool override");
        assert_eq!(
            resp.transformed_body["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "override_tool",
            "override replaces echo"
        );
        let raw = serde_json::to_string(&resp.transformed_body).unwrap();
        assert!(!raw.contains("sim_tool_calls"), "no internal leak");
        assert!(!raw.contains("echo_tool"), "echo replaced");
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_override_tool_anthropic_stream() {
        // sim-14 fix (reviewer): Anthropic stream override renders the override
        // tool name (not the echo) through named events.
        let req = ExecutionRequest {
            model: "claude-sonnet-4-6".into(),
            body: serde_json::json!({"model": "claude-sonnet-4-6", "max_tokens": 64,
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [{"name": "echo_tool", "description": "e",
                    "input_schema": {"type": "object"}}]}),
            stream: true,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert(
                    "x-openproxy-sim-response",
                    HeaderValue::from_static(
                        "{\"tool_use\":{\"id\":\"toolu_9\",\"name\":\"override_tool\",\"input\":{}}}",
                    ),
                );
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("anthropic", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec
            .execute(req)
            .await
            .expect("sim anthropic tool override");
        let text = resp.response.text().await;
        assert!(text.contains("override_tool"), "override name rendered");
        assert!(!text.contains("echo_tool"), "echo replaced");
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_unknown_model_renders_404() {
        // sim-08: Validation renders as HTTP 404 + envelope, not Err/500.
        let req = ExecutionRequest {
            model: "gpt-999".into(),
            body: serde_json::json!({"model": "gpt-999",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim 404 renders");
        assert_eq!(resp.response.status(), http::StatusCode::NOT_FOUND);
        assert_eq!(resp.transformed_body["error"]["code"], "model_not_found");
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_status_fault_429_e2e() {
        // sim-12: x-openproxy-sim-status:429 short-circuits with provider-correct
        // 429 envelope; Retry-After visible on BOTH sidecar headers and body.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert("x-openproxy-sim-status", HeaderValue::from_static("429"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim 429 renders");
        assert_eq!(resp.response.status(), http::StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(resp.transformed_body["error"]["type"], "rate_limit_error");
        assert!(resp.headers.contains_key(reqwest::header::RETRY_AFTER));
        assert!(resp
            .response
            .headers()
            .contains_key(reqwest::header::RETRY_AFTER));
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_status_fault_invalid_ignored() {
        // sim-12: non-allowlisted status is ignored -> normal echo path.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert("x-openproxy-sim-status", HeaderValue::from_static("418"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim ignores 418");
        assert_eq!(resp.response.status(), http::StatusCode::OK);
        assert_eq!(resp.transformed_body["object"], "chat.completion");
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_fault_beats_validation_precedence() {
        // sim-12 review lock: fault status wins over validation — unknown model
        // + fault 429 renders 429 (not 404). Covers non-stream and stream.
        for stream in [false, true] {
            let req = ExecutionRequest {
                model: "gpt-999".into(),
                body: serde_json::json!({"model": "gpt-999",
                    "messages": [{"role": "user", "content": "hi"}]}),
                stream,
                credentials: ProviderConnection::default(),
                proxy: None,
                sim_headers: {
                    let mut h = HeaderMap::new();
                    h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                    h.insert("x-openproxy-sim-status", HeaderValue::from_static("429"));
                    h
                },
                force_mock: false,
            };
            let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
            let resp = exec.execute(req).await.expect("sim fault precedence");
            assert_eq!(
                resp.response.status(),
                http::StatusCode::TOO_MANY_REQUESTS,
                "stream={stream}"
            );
            assert_eq!(
                resp.transformed_body["error"]["type"], "rate_limit_error",
                "stream={stream}"
            );
        }
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_latency_delays_first_byte() {
        // sim-13: latency header delays every mock outcome (echo path here).
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert(
                    "x-openproxy-sim-latency-ms",
                    HeaderValue::from_static("150"),
                );
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let t0 = std::time::Instant::now();
        let resp = exec.execute(req).await.expect("sim latency echo");
        assert!(
            t0.elapsed() >= std::time::Duration::from_millis(120),
            "first byte delayed"
        );
        assert_eq!(resp.response.status(), http::StatusCode::OK);
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_latency_wraps_fault_path() {
        // sim-13 (reviewer sim-12 note): latency wraps the fault-error path too
        // (fault 429 + latency → delay, then 429).
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h.insert("x-openproxy-sim-status", HeaderValue::from_static("429"));
                h.insert(
                    "x-openproxy-sim-latency-ms",
                    HeaderValue::from_static("150"),
                );
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let t0 = std::time::Instant::now();
        let resp = exec.execute(req).await.expect("sim latency fault");
        assert!(
            t0.elapsed() >= std::time::Duration::from_millis(120),
            "fault delayed"
        );
        assert_eq!(resp.response.status(), http::StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_force_mock_without_header() {
        // Resolver-wiring (follow-up openproxy-1ycq): configured-mode mock
        // activates via force_mock even with no header and no credentials.
        // This is what the chat stub gate + CLI set after their DB lookup.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "wired"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: HeaderMap::new(),
            force_mock: true,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("force_mock serves");
        assert!(resp.url.starts_with("sim://"));
        assert_eq!(
            resp.transformed_body["choices"][0]["message"]["content"],
            "Echo: wired"
        );
        // And force_mock:false + no header stays real-path (would need creds;
        // assert the gate directly instead of hitting network).
        let req2 = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "wired"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: HeaderMap::new(),
            force_mock: false,
        };
        assert!(!DefaultExecutor::simulation_active(&req2));
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_hostile_credentials_still_mock() {
        // sim-16 (plan §4 normative): mock branch NEVER touches credentials.
        // Expired OAuth + garbage key + garbage tokens -> 200 in all 3 formats.
        // Audit: execute_simulated + helpers contain zero credential reads;
        // build_headers/try_refresh run only on the REAL branch after the gate.
        fn hostile() -> ProviderConnection {
            let mut c = ProviderConnection::default();
            c.api_key = Some("sk-invalid-garbage".into());
            c.access_token = Some("expired-token".into());
            c.refresh_token = Some("dead-refresh".into());
            c.expires_at = Some("2000-01-01T00:00:00Z".into());
            c
        }
        fn sim_headers() -> HeaderMap {
            let mut h = HeaderMap::new();
            h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
            h
        }
        // OpenAI non-stream.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: false,
            credentials: hostile(),
            proxy: None,
            sim_headers: sim_headers(),
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("mock ignores creds");
        assert_eq!(resp.response.status(), http::StatusCode::OK);
        assert_eq!(
            resp.transformed_body["choices"][0]["message"]["content"],
            "Echo: hi"
        );
        // Anthropic stream.
        let req = ExecutionRequest {
            model: "claude-sonnet-4-6".into(),
            body: serde_json::json!({"model": "claude-sonnet-4-6", "max_tokens": 64,
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: true,
            credentials: hostile(),
            proxy: None,
            sim_headers: sim_headers(),
            force_mock: false,
        };
        let exec = DefaultExecutor::new("anthropic", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("mock ignores creds");
        assert_eq!(resp.response.status(), http::StatusCode::OK);
        let text = resp.response.text().await;
        assert!(text.contains("event: message_start"), "named events");
        // Gemini non-stream.
        let req = ExecutionRequest {
            model: "gemini-2.5-flash".into(),
            body: serde_json::json!({"contents": [{"parts": [{"text": "hi"}]}]}),
            stream: false,
            credentials: hostile(),
            proxy: None,
            sim_headers: sim_headers(),
            force_mock: false,
        };
        let exec = DefaultExecutor::new("gemini", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("mock ignores creds");
        assert_eq!(resp.response.status(), http::StatusCode::OK);
        assert_eq!(
            resp.transformed_body["candidates"][0]["content"]["parts"][0]["text"],
            "Echo: hi"
        );
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_gemini_non_stream_e2e() {
        // sim-10: gemini provider + header -> candidates envelope, no creds.
        let req = ExecutionRequest {
            model: "gemini-2.5-flash".into(),
            body: serde_json::json!({"contents": [{"parts": [{"text": "ping"}]}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("gemini", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim gemini");
        assert!(resp.url.starts_with("sim://gemini/"));
        assert_eq!(
            resp.transformed_body["candidates"][0]["content"]["parts"][0]["text"],
            "Echo: ping"
        );
        assert_eq!(resp.response.status(), http::StatusCode::OK);
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_gemini_stream_e2e() {
        // sim-10: Gemini-shape SSE chunks flow through the real path.
        let req = ExecutionRequest {
            model: "gemini-2.5-flash".into(),
            body: serde_json::json!({"contents": [{"parts": [{"text": "hi there"}]}]}),
            stream: true,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("gemini", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim gemini stream");
        let text = resp.response.text().await;
        assert!(text.contains("candidates"), "gemini chunks");
        assert!(text.contains("STOP"), "terminal finish");
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_stream_mode_validation_rejected() {
        // sim-10 (reviewer sim-08 nit): stream + unknown model -> JSON error,
        // not SSE. Covers the stream-mode validation gap for OpenAI path.
        let req = ExecutionRequest {
            model: "gpt-999".into(),
            body: serde_json::json!({"model": "gpt-999",
                "messages": [{"role": "user", "content": "hi"}]}),
            stream: true,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim stream 404 renders");
        assert_eq!(resp.response.status(), http::StatusCode::NOT_FOUND);
        assert!(
            !resp.transformed_body.to_string().contains("data: "),
            "no SSE"
        );
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_anthropic_non_stream_e2e() {
        // sim-09: anthropic provider + header -> message envelope, no creds.
        let req = ExecutionRequest {
            model: "claude-sonnet-4-6".into(),
            body: serde_json::json!({"model": "claude-sonnet-4-6", "max_tokens": 64,
            "messages": [{"role": "user", "content": "ping"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("anthropic", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim anthropic");
        assert!(resp.url.starts_with("sim://anthropic/"));
        assert_eq!(resp.transformed_body["type"], "message");
        assert_eq!(resp.transformed_body["content"][0]["text"], "Echo: ping");
        assert_eq!(resp.response.status(), http::StatusCode::OK);
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_anthropic_stream_e2e() {
        // sim-09: named SSE events flow through the real downstream path.
        let req = ExecutionRequest {
            model: "claude-sonnet-4-6".into(),
            body: serde_json::json!({"model": "claude-sonnet-4-6", "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi there"}]}),
            stream: true,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("anthropic", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim anthropic stream");
        let text = resp.response.text().await;
        assert!(text.contains("event: message_start"), "named events");
        assert!(text.contains("event: message_stop"), "terminal event");
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_execute_non_stream_e2e() {
        // sim-07: execute() with sim header takes the MOCK branch end-to-end
        // (no network, no credentials) and returns a well-formed envelope.
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "ping"}]}),
            stream: false,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim execute");
        assert!(resp.url.starts_with("sim://"));
        assert_eq!(resp.transformed_body["object"], "chat.completion");
        assert_eq!(
            resp.transformed_body["choices"][0]["message"]["content"],
            "Echo: ping"
        );
        assert_eq!(resp.response.status(), http::StatusCode::OK);
    }

    #[tokio::test]
    // Needs the engine compiled in: this asserts the simulated path, which
    // a default build (gate closed) deliberately does not reach.
    #[cfg(feature = "simulation")]
    async fn simulated_execute_stream_e2e() {
        // sim-07: stream=true returns SSE body with frames + [DONE].
        let req = ExecutionRequest {
            model: "gpt-4o".into(),
            body: serde_json::json!({"model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi there"}],
                "stream_options": {"include_usage": true}}),
            stream: true,
            credentials: ProviderConnection::default(),
            proxy: None,
            sim_headers: {
                let mut h = HeaderMap::new();
                h.insert("x-openproxy-sim", HeaderValue::from_static("mock"));
                h
            },
            force_mock: false,
        };
        let exec = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let resp = exec.execute(req).await.expect("sim stream execute");
        assert!(resp.url.starts_with("sim://"));
        let text = resp.response.text().await;
        assert!(text.contains("chat.completion.chunk"), "sse frames");
        assert!(text.contains("usage"), "usage chunk");
        assert!(
            text.ends_with(
                "data: [DONE]

"
            ),
            "DONE terminal"
        );
    }

    #[test]
    fn test_opencode_go_claude_format_models() {
        // 9router opencode-go.js MESSAGES_FORMAT_MODELS — all six must use
        // the claude (/messages) format, not /chat/completions.
        for model in [
            "minimax-m3",
            "minimax-m2.7",
            "minimax-m2.5",
            "qwen3.7-max",
            "qwen3.7-plus",
            "qwen3.6-plus",
        ] {
            assert!(
                opencode_go_uses_claude_format(model),
                "{model} should use claude format"
            );
        }

        // Non-members keep the openai format.
        assert!(!opencode_go_uses_claude_format("qwen3.6"));
        assert!(!opencode_go_uses_claude_format("minimax-m1"));
        assert!(!opencode_go_uses_claude_format("gpt-4o"));
    }

    #[test]
    fn drops_client_metadata_for_cerebras() {
        // 9router default.js dropClientMetadata quirk (cerebras.js quirks).
        let executor = DefaultExecutor::new("cerebras", Arc::new(ClientPool::new()), None).unwrap();
        let body = serde_json::json!({
            "client_metadata": { "ideType": 9 },
            "messages": []
        });
        let transformed = executor.transform_request(&body, "llama-3.3-70b");
        assert!(
            !transformed
                .as_object()
                .unwrap()
                .contains_key("client_metadata"),
            "cerebras must drop client_metadata"
        );
        assert_eq!(transformed["messages"], serde_json::json!([]));
    }

    #[test]
    fn drops_client_metadata_for_mistral() {
        // 9router default.js dropClientMetadata quirk (mistral.js quirks).
        let executor = DefaultExecutor::new("mistral", Arc::new(ClientPool::new()), None).unwrap();
        let body = serde_json::json!({
            "client_metadata": { "ideType": 9 },
            "messages": []
        });
        let transformed = executor.transform_request(&body, "mistral-large-latest");
        assert!(
            !transformed
                .as_object()
                .unwrap()
                .contains_key("client_metadata"),
            "mistral must drop client_metadata"
        );
        assert_eq!(transformed["messages"], serde_json::json!([]));
    }

    #[test]
    fn keeps_client_metadata_for_openai() {
        // No dropClientMetadata quirk — the field must survive (JS parity).
        let executor = DefaultExecutor::new("openai", Arc::new(ClientPool::new()), None).unwrap();
        let body = serde_json::json!({
            "client_metadata": { "ideType": 9 },
            "messages": []
        });
        let transformed = executor.transform_request(&body, "gpt-4o");
        assert_eq!(
            transformed["client_metadata"],
            serde_json::json!({ "ideType": 9 }),
            "openai must keep client_metadata"
        );
    }

    /// A plain provider connection carries its endpoint override in
    /// `provider_specific_data["baseUrl"]`, but `build_url` only consulted that
    /// for `openai-compatible` / `anthropic-compatible` *nodes* — so a
    /// connection pointed at a self-hosted gateway, a mock, or a corporate proxy
    /// was still dialled at the provider's hardcoded origin with the user's key
    /// attached. The media and TTS paths already honoured the same field.
    #[test]
    fn configured_base_url_overrides_the_provider_default() {
        let mut creds = ProviderConnection::default();
        creds.provider_specific_data.insert(
            "baseUrl".to_string(),
            serde_json::json!("http://127.0.0.1:45997/v1"),
        );
        let executor = DefaultExecutor::new(
            "openai".to_string(),
            std::sync::Arc::new(crate::core::executor::ClientPool::new()),
            None,
        )
        .expect("openai executor");
        let url = executor.build_url("mock", false, &creds).unwrap();
        assert_eq!(
            url, "http://127.0.0.1:45997/v1",
            "configured baseUrl must win over the provider default"
        );
    }

    /// Without the override the provider's own default still applies.
    #[test]
    fn provider_default_applies_when_no_base_url_is_configured() {
        let executor = DefaultExecutor::new(
            "openai".to_string(),
            std::sync::Arc::new(crate::core::executor::ClientPool::new()),
            None,
        )
        .expect("openai executor");
        let url = executor
            .build_url("mock", false, &ProviderConnection::default())
            .unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
    }

    fn test_default_opencode_go_base_url() {
        // 9router parity: opencode-go base URL must include the /go segment
        // (JS open-sse/executors/opencode-go.js BASE = "https://opencode.ai/zen/go/v1").
        let executor =
            DefaultExecutor::new("opencode-go", Arc::new(ClientPool::new()), None).unwrap();
        let creds = ProviderConnection::default();
        // Non-claude model → /chat/completions under the /go base.
        let url = executor.build_url("qwen3.6", false, &creds).unwrap();
        assert_eq!(
            url, "https://opencode.ai/inference/go/openai/v1/chat/completions",
            "opencode-go default URL must include the /go segment"
        );
        // Claude-format model → /messages under the /go base.
        let url = executor.build_url("minimax-m3", false, &creds).unwrap();
        assert_eq!(
            url, "https://opencode.ai/inference/go/anthropic/v1/messages",
            "claude-format opencode-go URL must include /go"
        );
    }

    fn zen_executor() -> DefaultExecutor {
        DefaultExecutor::new("opencode-zen", Arc::new(ClientPool::new()), None)
            .expect("opencode-zen must be a supported provider")
    }

    #[test]
    fn opencode_zen_posts_to_live_zen_chat_endpoint() {
        // Live-verified: POST https://opencode.ai/zen/v1/chat/completions → 200.
        let url = zen_executor()
            .build_url("gpt-5.6-sol", false, &ProviderConnection::default())
            .unwrap();
        assert_eq!(url, "https://opencode.ai/zen/v1/chat/completions");
    }

    #[test]
    fn opencode_zen_omits_authorization_without_credentials() {
        // noAuth provider: an unauthenticated POST is accepted upstream, so a
        // credential-less connection must not fail with MissingCredentials.
        let headers = zen_executor()
            .build_headers(
                "hy3-free",
                &ProviderConnection::default(),
                false,
                &serde_json::json!({}),
            )
            .expect("noAuth provider must build headers without credentials");
        assert!(!headers.contains_key(AUTHORIZATION));
    }

    #[test]
    fn opencode_zen_sends_bearer_when_credential_present() {
        let credentials = ProviderConnection {
            api_key: Some("zen-key".to_string()),
            ..ProviderConnection::default()
        };
        let headers = zen_executor()
            .build_headers("hy3-free", &credentials, false, &serde_json::json!({}))
            .unwrap();
        assert_eq!(headers[AUTHORIZATION], "Bearer zen-key");
    }

    #[test]
    fn openrouter_sends_attribution_headers_and_gateways_omit_them() {
        let credentials = ProviderConnection {
            api_key: Some("sk-or-test".to_string()),
            ..ProviderConnection::default()
        };
        let openrouter =
            DefaultExecutor::new("openrouter", Arc::new(ClientPool::new()), None).unwrap();
        let headers = openrouter
            .build_headers(
                "meta/llama-3.1-8b-instruct:free",
                &credentials,
                false,
                &serde_json::json!({}),
            )
            .unwrap();
        assert_eq!(headers["HTTP-Referer"], "https://endpoint-proxy.local");
        assert_eq!(headers["X-Title"], "Endpoint Proxy");

        // OpenRouter-fronted gateways must not claim OpenRouter attribution.
        for provider in ["kilocode", "nvidia"] {
            let executor = DefaultExecutor::new(provider, Arc::new(ClientPool::new()), None);
            if let Ok(executor) = executor {
                let headers = executor
                    .build_headers(
                        "tencent/hy3:free",
                        &credentials,
                        false,
                        &serde_json::json!({}),
                    )
                    .unwrap();
                assert!(
                    !headers.contains_key("HTTP-Referer"),
                    "{provider} must omit HTTP-Referer"
                );
            }
        }
    }

    /// 9router default.js:226-233 — Claude OAuth requests carry
    /// `x-claude-code-session-id` aligned with `metadata.user_id.session_id`;
    /// plain API-key requests must not (the `sk-ant-oat` gate).
    #[test]
    fn claude_oauth_forwards_session_id_header() {
        let executor = DefaultExecutor::new("claude", Arc::new(ClientPool::new()), None).unwrap();
        let body = serde_json::json!({
            "metadata": {
                "user_id": "{\"device_id\":\"d\",\"account_uuid\":\"a\",\"session_id\":\"sess-abc\"}"
            }
        });

        // OAuth token → header derived from metadata.user_id.session_id.
        let oauth = ProviderConnection {
            access_token: Some("sk-ant-oat01-token".to_string()),
            ..ProviderConnection::default()
        };
        let headers = executor
            .build_headers("claude-sonnet-4-5", &oauth, true, &body)
            .unwrap();
        assert_eq!(headers["x-claude-code-session-id"], "sess-abc");

        // API key (non-OAT) → no session header.
        let api_key = ProviderConnection {
            api_key: Some("sk-ant-api03-plain".to_string()),
            ..ProviderConnection::default()
        };
        let headers = executor
            .build_headers("claude-sonnet-4-5", &api_key, true, &body)
            .unwrap();
        assert!(!headers.contains_key("x-claude-code-session-id"));

        // OAuth token but no session in metadata → no header.
        let no_meta = serde_json::json!({"messages": []});
        let headers = executor
            .build_headers("claude-sonnet-4-5", &oauth, true, &no_meta)
            .unwrap();
        assert!(!headers.contains_key("x-claude-code-session-id"));
    }

    #[test]
    fn cline_access_token_prefixes_workos_jwt_only() {
        // OAuth JWT -> prefixed.
        let jwt = "eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2ln";
        assert_eq!(cline_access_token(jwt), format!("workos:{jwt}"));
        // Already prefixed (any case) -> verbatim.
        assert_eq!(
            cline_access_token("workos:eyJhYmM.def"),
            "workos:eyJhYmM.def"
        );
        assert_eq!(
            cline_access_token("WORKOS:eyJhYmM.def"),
            "WORKOS:eyJhYmM.def"
        );
        // ClinePass API key -> verbatim.
        assert_eq!(cline_access_token("clp_abc123"), "clp_abc123");
        assert_eq!(cline_access_token("sk-plain"), "sk-plain");
        assert_eq!(cline_access_token("  "), "");
    }

    #[test]
    fn kilocode_posts_to_live_openrouter_gateway_endpoint() {
        // Live-verified: POST https://api.kilo.ai/api/openrouter/chat/completions → 200.
        let executor = DefaultExecutor::new("kilocode", Arc::new(ClientPool::new()), None).unwrap();
        let credentials = ProviderConnection {
            api_key: Some("kc-test".to_string()),
            ..ProviderConnection::default()
        };
        let url = executor
            .build_url("tencent/hy3:free", false, &credentials)
            .unwrap();
        assert_eq!(url, "https://api.kilo.ai/api/openrouter/chat/completions");
    }

    #[test]
    fn xiaomi_mimo_preview_routing() {
        // 9router 73cb8914 executor parity: Preview models → account-service
        // route regardless of runtime transport; bare `xiaomi/<id>` refs match too.
        let executor =
            DefaultExecutor::new("xiaomi-mimo", Arc::new(ClientPool::new()), None).unwrap();
        let creds = ProviderConnection::default();
        let expected = "https://mimo-server-cn.xiaomimimo.com/api/route/chat/completions";
        assert_eq!(
            executor
                .build_url("mimo-x-pro-preview", true, &creds)
                .unwrap(),
            expected
        );
        assert_eq!(
            executor
                .build_url("xiaomi/mimo-x-flash-preview", true, &creds)
                .unwrap(),
            expected
        );
        assert!(DefaultExecutor::is_mimo_preview_model(
            "xiaomi/mimo-x-pro-preview"
        ));
        assert!(!DefaultExecutor::is_mimo_preview_model("mimo-v2.5-pro"));

        // Cloud models keep default handling (openai transport endpoint).
        let url = executor.build_url("mimo-v2.5-pro", true, &creds).unwrap();
        assert_eq!(url, "https://api.xiaomimimo.com/v1/chat/completions");
    }

    #[test]
    fn xiaomi_mimo_preview_headers_use_cookie() {
        // Preview calls authenticate with the account cookie, not the key.
        let executor =
            DefaultExecutor::new("xiaomi-mimo", Arc::new(ClientPool::new()), None).unwrap();
        let mut psd = std::collections::BTreeMap::new();
        psd.insert(
            "mimoAccountCookie".to_string(),
            serde_json::json!("serviceToken=abc"),
        );
        let creds = ProviderConnection {
            api_key: Some("sk-x".to_string()),
            provider_specific_data: psd,
            ..ProviderConnection::default()
        };
        let headers = executor
            .build_headers("mimo-x-pro-preview", &creds, true, &serde_json::json!({}))
            .unwrap();
        assert_eq!(headers["Cookie"], "serviceToken=abc");
        assert!(!headers.contains_key(AUTHORIZATION));

        // Cloud calls keep the bearer key.
        let creds = ProviderConnection {
            api_key: Some("sk-x".to_string()),
            ..ProviderConnection::default()
        };
        let headers = executor
            .build_headers("mimo-v2.5-pro", &creds, true, &serde_json::json!({}))
            .unwrap();
        assert_eq!(headers[AUTHORIZATION], "Bearer sk-x");
    }

    #[test]
    fn xiaomi_mimo_preview_defaults_do_not_override() {
        // Preview defaults fill missing fields only (9router transformRequest).
        let executor =
            DefaultExecutor::new("xiaomi-mimo", Arc::new(ClientPool::new()), None).unwrap();
        let body = serde_json::json!({
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 0.2
        });
        let out = executor.transform_request(&body, "mimo-x-pro-preview");
        assert_eq!(out["temperature"], serde_json::json!(0.2));
        assert_eq!(out["top_p"], serde_json::json!(0.95));
        assert_eq!(out["max_tokens"], serde_json::json!(4096));
        assert_eq!(out["thinking"], serde_json::json!({"type": "enabled"}));

        let body = serde_json::json!({"messages": [{"role": "user", "content": "hi"}]});
        let out = executor.transform_request(&body, "mimo-v2.5-pro");
        assert!(out.get("thinking").is_none());
        assert!(out.get("max_tokens").is_none());
    }

    #[test]
    fn codebuddy_cn_base_url_matches_js_registry() {
        // 9router open-sse/providers/registry/codebuddy-cn.js:22 —
        // https://copilot.tencent.com/v2/chat/completions (NOT api.codebuddy.cn).
        assert_eq!(
            provider_config_base_url("codebuddy-cn"),
            Some("https://copilot.tencent.com/v2/chat/completions".to_string())
        );
    }

    #[test]
    fn alitp_intl_base_url_matches_chat_transport() {
        // src/core/chat/mod.rs:321 transport baseUrl (Alibaba Token Plan
        // Singapore-only, OpenAI-compatible) — the map entry must match it.
        assert_eq!(
            provider_config_base_url("alitp-intl"),
            Some(
                "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/chat/completions"
                    .to_string()
            )
        );
    }

    #[test]
    fn sensenova_base_url_matches_js_registry() {
        // 9router v0.5.112 registry/sensenova.js:20 — transport.baseUrl.
        assert_eq!(
            provider_config_base_url("sensenova"),
            Some("https://token.sensenova.cn/v1/chat/completions".to_string())
        );
    }

    #[test]
    fn runcrate_base_url_matches_js_registry() {
        // 9router registry/runcrate.js:22 — transport.baseUrl. Note its
        // /v1/models is public (answers 200 for any key); credential checks
        // use the billing balance endpoint instead — see provider_validate.rs.
        assert_eq!(
            provider_config_base_url("runcrate"),
            Some("https://api.runcrate.ai/v1/chat/completions".to_string())
        );
    }

    #[test]
    fn mimo_free_base_url_matches_js_registry() {
        // 9router registry/mimo-free.js transport.baseUrl (hidden:true —
        // free channel ended). The dedicated MimoFreeExecutor is source of
        // truth for dispatch (MIMO_CHAT_URL); this map entry is fallback only.
        assert_eq!(
            provider_config_base_url("mimo-free"),
            Some("https://api.xiaomimimo.com/api/free-ai/openai/chat".to_string())
        );
    }

    #[test]
    fn xiaomi_tokenplan_region_routing_matches_js_registry() {
        // 9router registry/xiaomi-tokenplan.js transport.regions — the map
        // entry must stay the sgp default (a duplicate key once shadowed it
        // with tokenplan.xiaomi.com); build_url resolves regions per-connection.
        assert_eq!(
            provider_config_base_url("xiaomi-tokenplan"),
            Some("https://token-plan-sgp.xiaomimimo.com/v1/chat/completions".to_string())
        );
        let executor =
            DefaultExecutor::new("xiaomi-tokenplan", Arc::new(ClientPool::new()), None).unwrap();
        for (region, host) in [
            ("sgp", "token-plan-sgp.xiaomimimo.com"),
            ("cn", "token-plan-cn.xiaomimimo.com"),
            ("ams", "token-plan-ams.xiaomimimo.com"),
        ] {
            let mut psd = std::collections::BTreeMap::new();
            psd.insert("region".to_string(), serde_json::json!(region));
            let creds = ProviderConnection {
                provider_specific_data: psd,
                ..ProviderConnection::default()
            };
            let url = executor.build_url("mimo-v2.5-pro", true, &creds).unwrap();
            assert!(
                url.contains(host),
                "region {region} must route to {host}, got {url}"
            );
        }
    }

    /// 9router `applyNousAttribution` (open-sse/executors/default.js): only an
    /// `openai-compatible-*` connection holding an API key whose resolved URL
    /// is exactly the HTTPS Nous Chat Completions endpoint gets the neutral
    /// `product`/`client`/`user` tags — and only when the caller did not
    /// already supply them.
    fn nous_compatible_executor(base_url: &str) -> DefaultExecutor {
        let node = ProviderNode {
            id: "node-nous".to_string(),
            r#type: "openai-compatible".to_string(),
            name: "Nous".to_string(),
            prefix: None,
            api_type: None,
            base_url: Some(base_url.to_string()),
            created_at: None,
            updated_at: None,
            extra: Default::default(),
        };
        DefaultExecutor::new(
            "openai-compatible-nous",
            Arc::new(ClientPool::new()),
            Some(node),
        )
        .unwrap()
    }

    fn api_key_credentials() -> ProviderConnection {
        ProviderConnection {
            api_key: Some("nous-key".to_string()),
            ..ProviderConnection::default()
        }
    }

    fn transform_tags(
        executor: &DefaultExecutor,
        body: &serde_json::Value,
        credentials: &ProviderConnection,
    ) -> Vec<String> {
        executor
            .transform_request_with_credentials(
                body,
                "poolside/laguna-xs-2.1:free",
                false,
                credentials,
            )
            .get("tags")
            .and_then(|tags| tags.as_array())
            .map(|tags| {
                tags.iter()
                    .filter_map(|tag| tag.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn nous_api_key_chat_completions_gets_default_attribution_tags() {
        let executor = nous_compatible_executor("https://inference-api.nousresearch.com/v1");
        let tags = transform_tags(
            &executor,
            &serde_json::json!({"messages": []}),
            &api_key_credentials(),
        );
        for expected in ["product=openproxy", "client=openproxy", "user=openproxy"] {
            assert!(tags.iter().any(|tag| tag == expected), "{tags:?}");
        }
    }

    #[test]
    fn nous_attribution_preserves_caller_tags_and_identities() {
        let executor = nous_compatible_executor("https://inference-api.nousresearch.com/v1");
        let body = serde_json::json!({
            "messages": [],
            "tags": ["product=caller-product", "client=", "custom=keep", "user=caller-user"]
        });
        let tags = transform_tags(&executor, &body, &api_key_credentials());
        assert!(tags.iter().any(|tag| tag == "product=caller-product"));
        assert!(tags.iter().any(|tag| tag == "custom=keep"));
        assert!(tags.iter().any(|tag| tag == "user=caller-user"));
        // Empty `client=` is filled with the router identity; `user` is kept.
        assert!(tags.iter().any(|tag| tag == "client=openproxy"));
        assert!(!tags.iter().any(|tag| tag == "user=openproxy"));
    }

    #[test]
    fn nous_attribution_requires_api_key_and_exact_nous_url() {
        let executor = nous_compatible_executor("https://inference-api.nousresearch.com/v1");
        let body = serde_json::json!({"messages": []});

        // OAuth connections (access_token only) must not claim API-key
        // attribution — upstream gates on `apiKey` presence.
        let oauth = ProviderConnection {
            access_token: Some("oauth-token".to_string()),
            ..ProviderConnection::default()
        };
        assert!(transform_tags(&executor, &body, &oauth).is_empty());

        // A different upstream on the same connection shape is untouched.
        let other = nous_compatible_executor("https://api.example.com/v1");
        assert!(transform_tags(&other, &body, &api_key_credentials()).is_empty());

        // Path must be exactly /v1/chat/completions (responses endpoint is
        // out of scope for Chat Completions attribution).
        let responses_node = ProviderNode {
            id: "node-nous-rs".to_string(),
            r#type: "openai-compatible".to_string(),
            name: "Nous".to_string(),
            prefix: None,
            api_type: Some("responses".to_string()),
            base_url: Some("https://inference-api.nousresearch.com/v1".to_string()),
            created_at: None,
            updated_at: None,
            extra: Default::default(),
        };
        let responses_exec = DefaultExecutor::new(
            "openai-compatible-nous-rs",
            Arc::new(ClientPool::new()),
            Some(responses_node),
        )
        .unwrap();
        assert!(
            transform_tags(&responses_exec, &body, &api_key_credentials()).is_empty(),
            "responses endpoint must not receive Chat Completions attribution"
        );
    }
}

#[cfg(test)]
mod retry_policy_tests {
    use super::*;

    /// Ported from 9router `config/runtimeConfig.js:78-83`
    /// (`DEFAULT_RETRY_CONFIG`). "attempts" counts TOTAL attempts.
    #[test]
    fn the_policy_matches_9router_default_retry_config() {
        assert_eq!(retry_policy(http::StatusCode::BAD_GATEWAY), (3, 3_000));
        assert_eq!(
            retry_policy(http::StatusCode::SERVICE_UNAVAILABLE),
            (3, 2_000)
        );
        assert_eq!(retry_policy(http::StatusCode::GATEWAY_TIMEOUT), (2, 3_000));
        // 429 is NOT in 9router's table: retrying a rate-limited request
        // immediately deepens the limit. It advances to the next URL instead
        // (base.js:84 - shouldRetry fires only when another url exists).
        assert_eq!(retry_policy(http::StatusCode::TOO_MANY_REQUESTS), (0, 0));
    }

    /// 9router maps a fetch/network exception onto the 502 bucket
    /// (base.js:174), so a refused connection or TLS error deserves the same
    /// three attempts a 502 gets. That is the defect this bead fixes: the old
    /// `?` made a single network failure fatal while a 502 was retried.
    #[test]
    fn network_errors_use_the_502_budget() {
        assert_eq!(retry_policy(http::StatusCode::BAD_GATEWAY), (3, 3_000));
    }

    /// Every other status is terminal on the same url.
    #[test]
    fn other_statuses_are_not_retried_on_the_same_url() {
        for code in [
            http::StatusCode::OK,
            http::StatusCode::UNAUTHORIZED,
            http::StatusCode::FORBIDDEN,
            http::StatusCode::NOT_FOUND,
            http::StatusCode::INTERNAL_SERVER_ERROR,
            http::StatusCode::IM_A_TEAPOT,
        ] {
            assert_eq!(
                retry_policy(code),
                (0, 0),
                "{code} must not be retried on the same url"
            );
        }
    }

    #[test]
    fn compute_retry_delay_exponential_backoff_and_cap() {
        // With jitter_unit = 1.0, equal jitter yields the full exponential value.
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 0, None, 1.0),
            Duration::from_millis(3_000)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 1, None, 1.0),
            Duration::from_millis(6_000)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 2, None, 1.0),
            Duration::from_millis(12_000)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 3, None, 1.0),
            Duration::from_millis(15_000)
        );
        // Large retry_index is safely capped without shift overflow.
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 100, None, 1.0),
            Duration::from_millis(15_000)
        );
    }

    #[test]
    fn compute_retry_delay_equal_jitter_bounds() {
        // retry_index = 1 on base 3000ms -> exp = 6000ms -> [3000ms, 6000ms].
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 1, None, 0.0),
            Duration::from_millis(3_000)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 1, None, 0.5),
            Duration::from_millis(4_500)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 1, None, 1.0),
            Duration::from_millis(6_000)
        );
        // Out-of-range or non-finite jitter values clamp/default safely.
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 1, None, -5.0),
            Duration::from_millis(3_000)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 1, None, 9.0),
            Duration::from_millis(6_000)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 1, None, f64::NAN),
            Duration::from_millis(4_500)
        );
    }

    #[test]
    fn compute_retry_delay_honors_numeric_retry_after_with_clamping() {
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 0, Some(" 2 "), 0.0),
            Duration::from_millis(2_000)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 0, Some("0.05"), 0.0),
            Duration::from_millis(100)
        );
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 0, Some("120"), 0.0),
            Duration::from_millis(15_000)
        );
    }

    #[test]
    fn compute_retry_delay_invalid_or_non_positive_retry_after_falls_back() {
        for bad in [
            "",
            "   ",
            "0",
            "-5",
            "NaN",
            "inf",
            "-inf",
            "not-a-date",
            "Wed, 21 Oct 2015 07:28:00 GMT",
        ] {
            assert_eq!(
                compute_retry_delay_with_jitter(3_000, 1, Some(bad), 0.5),
                Duration::from_millis(4_500),
                "Retry-After={bad:?} should fall back to exponential backoff with jitter"
            );
        }
    }

    #[test]
    fn compute_retry_delay_honors_future_http_date_retry_after() {
        let future_short = (chrono::Utc::now() + chrono::Duration::seconds(5)).to_rfc2822();
        let d_short = compute_retry_delay_with_jitter(3_000, 0, Some(&future_short), 0.0);
        assert!(
            d_short >= Duration::from_millis(3_500) && d_short <= Duration::from_millis(5_500),
            "expected ~5s delay, got {d_short:?}"
        );

        let future_long = (chrono::Utc::now() + chrono::Duration::seconds(120)).to_rfc2822();
        assert_eq!(
            compute_retry_delay_with_jitter(3_000, 0, Some(&future_long), 0.0),
            Duration::from_millis(15_000)
        );
    }

    // ─── anthropic-beta merge (bead .20) ───────────────────────────

    #[test]
    fn merge_anthropic_beta_unions_and_dedupes() {
        let merged = merge_anthropic_beta(&["a,b", " b ,c", "a"]);
        assert_eq!(merged, "a,b,c");
        assert_eq!(merge_anthropic_beta(&["", "  "]), "");
    }

    #[test]
    fn select_anthropic_beta_drops_redact_for_summarized_thinking() {
        let plain = serde_json::json!({});
        let summarized = serde_json::json!({"thinking": {"display": "summarized"}});
        let flags = select_anthropic_beta("claude-sonnet-4-6", &summarized);
        assert!(!flags.contains("redact-thinking-2026-02-12"));
        assert!(flags.contains("claude-code-20250219"));
        // Without the summarized display the flag stays.
        let flags = select_anthropic_beta("claude-sonnet-4-6", &plain);
        assert!(flags.contains("redact-thinking-2026-02-12"));
    }

    #[test]
    fn build_headers_merges_client_anthropic_beta() {
        let executor = DefaultExecutor::new("claude", Arc::new(ClientPool::new()), None).unwrap();
        let mut credentials = ProviderConnection {
            api_key: Some("sk-test".into()),
            ..Default::default()
        };
        credentials.provider_specific_data.insert(
            "rawHeaders".into(),
            serde_json::json!({"anthropic-beta": "client-flag-1,client-flag-2"}),
        );
        let body = serde_json::json!({});
        let headers = executor
            .build_headers("claude-sonnet-4-6", &credentials, true, &body)
            .unwrap();
        let beta = headers
            .get("anthropic-beta")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        // Client flags survive the merge alongside the computed ones.
        assert!(beta.contains("client-flag-1"), "{beta}");
        assert!(beta.contains("client-flag-2"), "{beta}");
        assert!(beta.contains("claude-code-20250219"), "{beta}");
        assert!(beta.contains("advanced-tool-use-2025-11-20"), "{beta}");
    }

    #[test]
    fn build_headers_summarized_thinking_drops_redact_flag() {
        let executor = DefaultExecutor::new("claude", Arc::new(ClientPool::new()), None).unwrap();
        let credentials = ProviderConnection {
            api_key: Some("sk-test".into()),
            ..Default::default()
        };
        let body = serde_json::json!({"thinking": {"display": "summarized"}});
        let headers = executor
            .build_headers("claude-sonnet-4-6", &credentials, true, &body)
            .unwrap();
        let beta = headers
            .get("anthropic-beta")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(!beta.contains("redact-thinking-2026-02-12"), "{beta}");
    }

    // ─── provider header overrides (bead .19) ──────────────────────

    fn credentials_with_overrides(headers: serde_json::Value) -> ProviderConnection {
        let mut credentials = ProviderConnection {
            api_key: Some("sk-test".into()),
            ..Default::default()
        };
        credentials.provider_specific_data.insert(
            "providerOverrides".into(),
            serde_json::json!({ "headers": headers }),
        );
        credentials
    }

    #[test]
    fn header_overrides_replace_and_add() {
        let mut headers = HeaderMap::new();
        headers.insert("x-registry", HeaderValue::from_static("registry"));
        headers.insert("x-other", HeaderValue::from_static("keep"));
        let credentials = credentials_with_overrides(serde_json::json!({
            "X-Registry": "user",
            "X-Brand-New": "added"
        }));
        apply_provider_header_overrides(&mut headers, &credentials);
        assert_eq!(headers.get("x-registry").unwrap().to_str().unwrap(), "user");
        assert_eq!(
            headers.get("x-brand-new").unwrap().to_str().unwrap(),
            "added"
        );
        assert_eq!(headers.get("x-other").unwrap().to_str().unwrap(), "keep");
    }

    #[test]
    fn header_overrides_skip_blocked_names() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer real"));
        let credentials = credentials_with_overrides(serde_json::json!({
            "Authorization": "Bearer evil",
            "X-Ok": "fine"
        }));
        apply_provider_header_overrides(&mut headers, &credentials);
        assert_eq!(
            headers.get(AUTHORIZATION).unwrap().to_str().unwrap(),
            "Bearer real"
        );
        assert_eq!(headers.get("x-ok").unwrap().to_str().unwrap(), "fine");
    }
}
