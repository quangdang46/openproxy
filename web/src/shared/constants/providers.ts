// Provider definitions

import type {
  Provider,
  FreeTierInfo,
  ThinkingConfig,
  ServiceKind,
  MediaProviderKind,
  AuthMethod
} from "../../types";

/**
 * Per-region endpoints a provider offers. The registry carries these as data on
 * the provider entry itself; this type names the shape for the two modals that
 * read it, since `Provider` does not (yet) declare the field.
 */
export interface ProviderRegionConfig {
  regions?: Array<{ id: string; label: string; baseUrl?: string }>;
  defaultRegion?: string;
}

// Free Providers (kiro first, iflow last)
export const FREE_PROVIDERS: Record<string, Provider> = {
  kiro: { id: "kiro", alias: "kr", name: "Kiro AI", icon: "psychology_alt", color: "#FF6B35", website: "https://kiro.dev", notice: { signupUrl: "https://kiro.dev" } },
  qwen: { id: "qwen", alias: "qw", name: "Qwen Code", icon: "psychology", color: "#10B981", deprecated: true, deprecationNotice: "The standalone Qwen provider was removed upstream — its OAuth flow is gone, and its API-key route now runs on the 'alims-intl' (Alibaba Studio / DashScope international) transport. Use provider 'alims-intl' with a DashScope API key.", website: "https://modelstudio.console.alibabacloud.com", notice: { signupUrl: "https://modelstudio.console.alibabacloud.com/?apiKey=1" }, serviceKinds: ["llm", "tts", "stt"], ttsConfig: { baseUrl: "http://localhost:8000/v1/audio/speech", authType: "none", authHeader: "none", format: "openai", models: [{ id: "qwen3-tts", name: "Qwen3 TTS" }] } },
  "gemini-cli": { id: "gemini-cli", alias: "gc", name: "Gemini CLI", icon: "terminal", color: "#4285F4", deprecated: true, deprecationNotice: "Gemini CLI is designed exclusively for Gemini CLI. Using it with other tools (OpenClaw, Claude, Codex...) may result in account restrictions or bans.", website: "https://github.com/google-gemini/gemini-cli", notice: { signupUrl: "https://github.com/google-gemini/gemini-cli" } },
  qoder: { id: "qoder", alias: "qd", name: "Qoder AI", icon: "water_drop", color: "#EC4899", website: "https://qoder.com", notice: { apiKeyUrl: "https://qoder.com/account/integrations", signupUrl: "https://qoder.com" }, authModes: ["oauth", "apikey"], hasOAuth: true, authHint: "Personal Access Token (pt-...) from https://qoder.com/account/integrations", serviceKinds: ["llm"] },
  "qoder-cn": { id: "qoder-cn", alias: "qdcn", name: "Qoder CN", icon: "water_drop", color: "#EC4899", website: "https://qoder.com.cn", notice: { apiKeyUrl: "https://qoder.com.cn/account/integrations", signupUrl: "https://qoder.com.cn" }, authModes: ["oauth", "apikey"], hasOAuth: true, authHint: "Personal Access Token (pt-...) from https://qoder.com.cn/account/integrations", serviceKinds: ["llm"] },
  iflow: { id: "iflow", alias: "if", name: "iFlow AI", icon: "water_drop", color: "#6366F1", website: "https://iflow.cn", notice: { signupUrl: "https://iflow.cn" } },
  "opencode-zen": { id: "opencode-zen", alias: "opencode-zen", name: "OpenCode Zen", icon: "terminal", color: "#E87040", textIcon: "OC", noAuth: true, passthroughModels: true, serviceKinds: ["llm", "systemone"], modelsFetcher: { url: "https://opencode.ai/zen/v1/models", type: "opencode-free" } },
  "devin-cli": { id: "devin-cli", alias: "dv", name: "Devin CLI", icon: "smart_toy", color: "#6366F1", textIcon: "DV", website: "https://devin.ai", notice: { signupUrl: "https://cli.devin.ai", text: "Install: `curl -fsSL https://cli.devin.ai/install.sh | bash` (macOS: `brew install --cask devin-cli`). Then run `devin auth login`. No API key needed." }, noAuth: true, hidden: true },
  "mimo-free": { id: "mimo-free", alias: "mmf", name: "MiMo Code Free", icon: "smart_toy", color: "#FF6900", textIcon: "MF", noAuth: true, hidden: true, passthroughModels: true, modelsFetcher: { url: "https://models.dev/api.json", type: "mimo-free" } },
  opencode: { id: "opencode", alias: "oc", name: "OpenCode Free", icon: "terminal", color: "#E87040", textIcon: "OC", noAuth: true, passthroughModels: true, serviceKinds: ["llm", "systemone"], modelsFetcher: { url: "https://opencode.ai/zen/v1/models", type: "opencode-free" } },
};

// Free Tier Providers (has free access but may require account/API key)
export const FREE_TIER_PROVIDERS: Record<string, Provider> = {
  openrouter: { id: "openrouter", alias: "openrouter", name: "OpenRouter", icon: "router", color: "#F97316", textIcon: "OR", website: "https://openrouter.ai", notice: { text: "Free tier: 27+ free models, no credit card needed, 200 req/day. After $10 credit: 1,000 req/day.", apiKeyUrl: "https://openrouter.ai/settings/keys" }, modelsFetcher: { url: "https://openrouter.ai/api/v1/models", type: "openrouter-free" }, passthroughModels: true, serviceKinds: ["llm", "embedding", "tts", "imageToText", "video", "systemone"], embeddingConfig: { baseUrl: "https://openrouter.ai/api/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "openai/text-embedding-3-small", name: "Text Embedding 3 Small (OpenRouter)", dimensions: 1536 }, { id: "openai/text-embedding-3-large", name: "Text Embedding 3 Large (OpenRouter)", dimensions: 3072 }, { id: "openai/text-embedding-ada-002", name: "Text Embedding Ada 002 (OpenRouter)", dimensions: 1536 }] }, imageConfig: { baseUrl: "https://openrouter.ai/api/v1/images/generations" }, videoConfig: { baseUrl: "https://openrouter.ai/api/v1/videos" } },
  nvidia: { id: "nvidia", alias: "nvidia", name: "NVIDIA NIM", icon: "developer_board", color: "#76B900", textIcon: "NV", website: "https://developer.nvidia.com/nim", notice: { text: "Free access for NVIDIA Developer Program members (prototyping & testing).", apiKeyUrl: "https://build.nvidia.com/settings/api-keys" }, serviceKinds: ["llm", "tts", "embedding", "stt"], ttsConfig: { baseUrl: "https://integrate.api.nvidia.com/v1/audio/speech", authType: "apikey", authHeader: "bearer", format: "nvidia-tts", models: [{ id: "fastpitch", name: "FastPitch" }, { id: "tacotron2", name: "Tacotron2" }] }, embeddingConfig: { baseUrl: "https://integrate.api.nvidia.com/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "nvidia/nv-embedqa-e5-v5", name: "NV EmbedQA E5 v5", dimensions: 1024 }] } },
  ollama: { id: "ollama", alias: "ollama", name: "Ollama Cloud", icon: "cloud", color: "#ffffffff", textIcon: "OL", website: "https://ollama.com", notice: { text: "Free tier: light usage, 1 cloud model at a time (limits reset every 5h & 7d). Pro $20/mo · Max $100/mo.", apiKeyUrl: "https://ollama.com/settings/keys" }, serviceKinds: ["llm", "webFetch", "systemone"], fetchConfig: { baseUrl: "https://ollama.com/api/web_fetch", method: "POST", authType: "apikey", authHeader: "bearer", formats: ["markdown"], maxCharacters: 200000, timeoutMs: 30000 } },
  vertex: { id: "vertex", alias: "vx", name: "Vertex AI", icon: "cloud", color: "#4285F4", textIcon: "VX", website: "https://cloud.google.com/vertex-ai", notice: { text: "New Google Cloud accounts get $300 free credits. Requires GCP project + Service Account with Vertex AI API enabled.", apiKeyUrl: "https://console.cloud.google.com/iam-admin/serviceaccounts" } },
  gemini: { id: "gemini", alias: "gemini", name: "Gemini", icon: "diamond", color: "#4285F4", textIcon: "GE", website: "https://ai.google.dev", notice: { apiKeyUrl: "https://aistudio.google.com/app/apikey" }, serviceKinds: ["llm", "embedding", "image", "imageToText", "webSearch", "tts", "stt"], searchViaChat: { defaultModel: "gemini-2.5-flash", pricingUrl: "https://ai.google.dev/pricing", freeTier: "Free tier: 15 RPM, 1M tokens/day on gemini-2.5-flash via AI Studio." }, embeddingConfig: { baseUrl: "https://generativelanguage.googleapis.com/v1beta/models", authType: "apikey", authHeader: "key", models: [{ id: "text-embedding-004", name: "Text Embedding 004", dimensions: 768 }, { id: "embedding-001", name: "Embedding 001", dimensions: 768 }] }, ttsConfig: { baseUrl: "https://generativelanguage.googleapis.com/v1beta/models", authType: "apikey", authHeader: "key", format: "gemini-tts" }, imageConfig: { baseUrl: "https://generativelanguage.googleapis.com/v1beta/models" }, sttConfig: { baseUrl: "https://generativelanguage.googleapis.com/v1beta/models", authType: "apikey", authHeader: "key", format: "gemini-stt", models: [{ id: "gemini-2.5-pro", name: "Gemini 2.5 Pro (Best)" }, { id: "gemini-2.5-flash", name: "Gemini 2.5 Flash" }, { id: "gemini-2.5-flash-lite", name: "Gemini 2.5 Flash Lite (Cheapest)" }, { id: "gemini-2.0-flash", name: "Gemini 2.0 Flash" }] } },
  "cloudflare-ai": { id: "cloudflare-ai", alias: "cf", name: "Cloudflare", icon: "cloud", color: "#F38020", textIcon: "CF", website: "https://developers.cloudflare.com/workers-ai/", notice: { text: "Workers AI free tier. Requires a Cloudflare API token and Account ID.", apiKeyUrl: "https://dash.cloudflare.com/profile/api-tokens" }, serviceKinds: ["llm", "image", "systemone"], imageConfig: { baseUrl: "https://api.cloudflare.com/client/v4/accounts" }, hasProviderSpecificData: true },
  byteplus: { id: "byteplus", alias: "bpm", name: "BytePlus ModelArk", icon: "cloud", color: "#2563EB", textIcon: "BP", website: "https://console.byteplus.com/ark", notice: { text: "Free credits for new accounts. Access to Seed 2.0, Kimi K2 Thinking, GLM 4.7, GPT-OSS-120B models.", apiKeyUrl: "https://console.byteplus.com/ark/region:ark+ap-southeast-1/apiKey" }, serviceKinds: ["llm"] },
  tokenrouter: { id: "tokenrouter", alias: "tr", name: "TokenRouter", icon: "router", color: "#EF4444", textIcon: "TR", website: "https://tokenrouter.com", notice: { text: "Free promotional models: qwen/qwen3.8-max-free, moonshotai/kimi-k3-free. Requires Bearer token authentication.", apiKeyUrl: "https://tokenrouter.com/settings/api-keys" }, serviceKinds: ["llm", "embedding", "image"], thinkingConfig: { options: ["low", "medium", "high", "xhigh", "max"], defaultMode: "high" }, embeddingConfig: { baseUrl: "https://api.tokenrouter.com/v1/embeddings", authType: "apikey", authHeader: "bearer" }, imageConfig: { baseUrl: "https://api.tokenrouter.com/v1/images/generations" } },
  // Free-tier providers whose canonical definitions live elsewhere
  // (FREE_PROVIDERS / OAUTH_PROVIDERS / APIKEY_PROVIDERS). Duplicated here so
  // the dashboard can categorize them as free tier without touching their
  // auth behavior. AI_PROVIDERS spreads OAUTH_PROVIDERS after this, so
  // kilocode's oauth+apikey authModes are preserved.
  "opencode-zen": { id: "opencode-zen", alias: "opencode-zen", name: "OpenCode Zen", icon: "terminal", color: "#E87040", textIcon: "OC", noAuth: true, passthroughModels: true, serviceKinds: ["llm", "systemone"], modelsFetcher: { url: "https://opencode.ai/zen/v1/models", type: "opencode-free" } },
  kilocode: { id: "kilocode", alias: "kc", name: "Kilo Code", icon: "code", color: "#FF6B35", textIcon: "KC", website: "https://kilocode.ai", notice: { signupUrl: "https://kilocode.ai", apiKeyUrl: "https://kilocode.ai" }, authModes: ["oauth", "apikey"], hasOAuth: true, priority: 40 },
};

// Single source of truth for free-tier provider IDs (categorization shared
// across backend + frontend). These are the providers the dashboard treats
// as free tier. Keep in sync with FREE_TIER_PROVIDERS above.
export const FREE_TIER_PROVIDER_IDS: string[] = [
  "nvidia",
  "opencode-zen",
  "openrouter",
  "kilocode",
  "ollama",
  "gemini",
  "modelscope",
  "aion",
  "agnes",
  "ai21",
  "ovhcloud",
  "groq",
  "mistral",
  "llm7",
  "sambanova",
  "kiro",
  "huggingface",
];

// O(1) membership lookup derived from the canonical ID list.
export const FREE_TIER_SET: Set<string> = new Set(FREE_TIER_PROVIDER_IDS);

// Helper: is the given provider id a free-tier provider?
export function isFreeTierProvider(id: string): boolean {
  return FREE_TIER_SET.has(id);
}

// Thinking config definitions
// options: list of selectable modes ("auto" = no override from server)
// defaultMode: fallback when user hasn't configured
// extended: claude-style thinking (thinking.type + budget_tokens) — used by most providers
// effort: openai-style reasoning_effort — only openai + codex
export const THINKING_CONFIG: Record<string, ThinkingConfig> = {
  extended: {
    options: ["auto", "on", "off"],
    defaultMode: "auto",
    defaultBudgetTokens: 10000
  },
  effort: {
    options: ["auto", "none", "low", "medium", "high"],
    defaultMode: "auto"
  }
};

// OAuth Providers
export const OAUTH_PROVIDERS: Record<string, Provider & ProviderRegionConfig> = {
  claude: { id: "claude", alias: "cc", name: "Claude Code", icon: "smart_toy", color: "#D97757", website: "https://claude.ai", notice: { signupUrl: "https://claude.ai" }, priority: 10 },
  antigravity: { id: "antigravity", alias: "ag", name: "Antigravity", icon: "rocket_launch", color: "#F59E0B", deprecated: true, deprecationNotice: "AG is designed exclusively for Antigravity IDE. Using it with other tools (OpenClaw, Claude, Codex...) may result in account restrictions or bans.", website: "https://antigravity.google", notice: { signupUrl: "https://antigravity.google" }, priority: 20 },
  codex: { id: "codex", alias: "cx", name: "OpenAI Codex", icon: "code", color: "#3B82F6", thinkingConfig: THINKING_CONFIG.effort, serviceKinds: ["llm", "image"], kindNotice: { image: "Requires a ChatGPT Plus (or higher) account. Free accounts are not supported for image generation." }, website: "https://chatgpt.com/codex", notice: { signupUrl: "https://chatgpt.com/codex" }, priority: 15 },
  github: { id: "github", alias: "gh", name: "GitHub Copilot", icon: "code", color: "#333333", serviceKinds: ["llm", "embedding"], embeddingConfig: { baseUrl: "https://api.githubcopilot.com/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "text-embedding-3-small", name: "Text Embedding 3 Small (GitHub)", dimensions: 1536 }, { id: "text-embedding-ada-002", name: "Text Embedding Ada 002 (GitHub)", dimensions: 1536 }] }, website: "https://github.com/features/copilot", notice: { signupUrl: "https://github.com/features/copilot" }, priority: 25, authModes: ["device_code"] },
  cursor: { id: "cursor", alias: "cu", name: "Cursor IDE", icon: "edit_note", color: "#00D4AA", website: "https://cursor.com", notice: { signupUrl: "https://cursor.com" }, priority: 30 },
  // Dual auth (OAuth device-code + API key) — merged in 68566f5; also under APIKEY_PROVIDERS.
  kimi: { id: "kimi", alias: "kimi", name: "Kimi", icon: "psychology", color: "#1E3A8A", textIcon: "KM", website: "https://kimi.moonshot.cn", notice: { signupUrl: "https://www.kimi.com/code", apiKeyUrl: "https://platform.moonshot.ai/console/api-keys" }, serviceKinds: ["llm", "webSearch"], searchViaChat: { defaultModel: "kimi-k3", pricingUrl: "https://platform.moonshot.ai/docs/pricing/chat" }, authModes: ["oauth", "apikey"], hasOAuth: true, priority: 42 },
  // Dual auth (OAuth device-code + API key) — api key is primary; device flow kept for compat (ad51c2ce).
  kilocode: { id: "kilocode", alias: "kc", name: "Kilo Code", icon: "code", color: "#FF6B35", textIcon: "KC", website: "https://kilocode.ai", notice: { signupUrl: "https://kilocode.ai", apiKeyUrl: "https://kilocode.ai" }, authModes: ["oauth", "apikey"], hasOAuth: true, priority: 40 },
  cline: { id: "cline", alias: "cl", name: "Cline", icon: "smart_toy", color: "#5B9BD5", textIcon: "CL", website: "https://cline.bot", notice: { signupUrl: "https://cline.bot" }, priority: 45 },
  // Dual auth (OAuth + API key) — also listed under APIKEY_PROVIDERS for key path.
  xai: { id: "xai", alias: "xai", name: "xAI (Grok)", icon: "auto_awesome", color: "#1DA1F2", textIcon: "XA", website: "https://x.ai", notice: { apiKeyUrl: "https://console.x.ai", signupUrl: "https://accounts.x.ai" }, serviceKinds: ["llm", "imageToText", "webSearch", "image", "video"], searchViaChat: { defaultModel: "grok-4.20-reasoning", pricingUrl: "https://x.ai/api#pricing" }, imageConfig: { baseUrl: "https://api.x.ai/v1/images/generations", method: "POST", authType: "apikey", authHeader: "bearer" }, videoConfig: { baseUrl: "https://api.x.ai/v1/videos" }, authModes: ["oauth", "apikey"], priority: 35 },
  // Grok CLI / Grok Build device-code OAuth (cli-chat-proxy.grok.com) — distinct from xai + grok-web.
  "grok-cli": {
    id: "grok-cli",
    alias: "gcli",
    name: "Grok CLI (Grok Build)",
    icon: "auto_awesome",
    color: "#1DA1F2",
    textIcon: "GC",
    website: "https://x.ai",
    notice: {
      text: "Sign in with your xAI / Grok account via device code. Uses Grok Build subscription credits (cli-chat-proxy.grok.com).",
      signupUrl: "https://grok.com/supergrok",
    },
    serviceKinds: ["llm"],
    authModes: ["oauth"],
    priority: 36,
  },
  trae: { id: "trae", alias: "trae", name: "Trae", icon: "bolt", color: "#FF6A00", textIcon: "TR", website: "https://www.trae.ai", notice: { signupUrl: "https://www.trae.ai" }, authModes: ["oauth"], hasOAuth: true, regions: [{ id: "cn", label: "China", baseUrl: "https://api.marscode.com" }, { id: "sg", label: "Singapore", baseUrl: "https://api.trae.ai" }, { id: "us", label: "United States", baseUrl: "https://www.trae.ai" }], defaultRegion: "cn" },
  windsurf: { id: "windsurf", alias: "ws", name: "Windsurf", icon: "surfing", color: "#14B8A6", website: "https://windsurf.com", notice: { signupUrl: "https://windsurf.com" }, authModes: ["oauth", "apikey"], hasOAuth: true },
  zed: { id: "zed", alias: "zd", name: "Zed", icon: "code", color: "#A855F7", website: "https://zed.dev", notice: { signupUrl: "https://zed.dev/native_app_signin" }, hasOAuth: true, hidden: true, passthroughModels: true },
  gitlab: { id: "gitlab", alias: "gitlab", name: "GitLab Duo", icon: "code", color: "#FC6D26", textIcon: "GL", website: "https://gitlab.com", notice: { signupUrl: "https://gitlab.com" }, hasOAuth: true, hidden: true },
  kimchi: { id: "kimchi", alias: "kimchi", name: "Kimchi", icon: "restaurant", color: "#FF521D", textIcon: "KC", website: "https://kimchi.dev", notice: { signupUrl: "https://app.kimchi.dev" }, serviceKinds: ["llm", "imageToText"], authModes: ["oauth", "apikey"], hasOAuth: true, passthroughModels: true },
  // Nous Portal device-code OAuth + inference API key (dual auth; canonical
  // entry also lives under APIKEY_PROVIDERS, same pattern as kimi/kilocode).
  nous: { id: "nous", alias: "nous", name: "Nous Research", icon: "science", color: "#7C3AED", textIcon: "NR", website: "https://nousresearch.com", notice: { signupUrl: "https://portal.nousresearch.com", apiKeyUrl: "https://portal.nousresearch.com" }, serviceKinds: ["llm", "imageToText"], authModes: ["oauth", "apikey"], hasOAuth: true, passthroughModels: true },
  clinepass: { id: "clinepass", alias: "clinepass", name: "ClinePass", icon: "vpn_key", color: "#5B9BD5", textIcon: "CP", website: "https://cline.bot", notice: { signupUrl: "https://app.cline.bot" }, authModes: ["apikey", "oauth"], hasOAuth: true },
  "codebuddy-cn": { id: "codebuddy-cn", alias: "cbcn", name: "CodeBuddy CN", icon: "smart_toy", color: "#006EFF", website: "https://copilot.tencent.com", notice: { signupUrl: "https://copilot.tencent.com" }, authModes: ["oauth", "apikey"], hasOAuth: true },
  "codebuddy-intl": { id: "codebuddy-intl", alias: "cbai", name: "CodeBuddy", icon: "smart_toy", color: "#006EFF", website: "https://www.codebuddy.ai", notice: { signupUrl: "https://www.codebuddy.ai" }, authModes: ["oauth", "apikey"], hasOAuth: true },
  // MiniMax Code (mcode) — PKCE device flow, per-site accounts
  // (agent.minimax.cn vs agent.minimax.io are separate sign-ins).
  "minimax-code": { id: "minimax-code", alias: "mm", name: "MiniMax Code", icon: "smart_toy", color: "#FF4D4F", textIcon: "MM", website: "https://agent.minimax.cn", notice: { signupUrl: "https://agent.minimax.cn" }, authModes: ["oauth"], hasOAuth: true, serviceKinds: ["llm"], modelsFetcher: { url: "https://agent.minimax.cn/mavis/api/v1/models?region=cn&buildEnv=prod", type: "minimax-code" } },
  "minimax-code-global": { id: "minimax-code-global", alias: "mmg", name: "MiniMax Code (Global)", icon: "smart_toy", color: "#FF4D4F", textIcon: "MM", website: "https://agent.minimax.io", notice: { signupUrl: "https://agent.minimax.io" }, authModes: ["oauth"], hasOAuth: true, serviceKinds: ["llm"], modelsFetcher: { url: "https://agent.minimax.io/mavis/api/v1/models?region=en&buildEnv=prod", type: "minimax-code" } },
};

export const APIKEY_PROVIDERS: Record<string, Provider & ProviderRegionConfig> = {
  // 9router registry/glm.js (commit 068ce87): dual-auth — paste an API key,
  // or OAuth-login with the Z.ai account (ZCode CLI polling flow) to
  // auto-mint a coding-plan key. Category upstream is `oauth`.
  glm: { id: "glm", alias: "glm", name: "Zai GLM Coding", icon: "code", color: "#2563EB", textIcon: "GL", website: "https://open.bigmodel.cn", notice: { apiKeyUrl: "https://open.bigmodel.cn/usercenter/apikeys", signupUrl: "https://chat.z.ai" }, serviceKinds: ["llm", "webSearch"], authModes: ["oauth", "apikey"], hasOAuth: true, searchConfig: { baseUrl: "https://api.z.ai/api/mcp/web_search_prime/mcp", method: "POST", authType: "apikey", authHeader: "bearer", costPerQuery: 0, searchTypes: ["web"], defaultMaxResults: 5, maxMaxResults: 50, timeoutMs: 10000, cacheTTLMs: 300000 } },
  "glm-cn": { id: "glm-cn", alias: "glm-cn", name: "GLM (China)", icon: "code", color: "#DC2626", textIcon: "GC", website: "https://open.bigmodel.cn", notice: { apiKeyUrl: "https://open.bigmodel.cn/usercenter/apikeys" } },
  kimi: { id: "kimi", alias: "kimi", name: "Kimi", icon: "psychology", color: "#1E3A8A", textIcon: "KM", website: "https://kimi.moonshot.cn", notice: { apiKeyUrl: "https://platform.moonshot.ai/console/api-keys", signupUrl: "https://www.kimi.com/code" }, serviceKinds: ["llm", "webSearch"], searchViaChat: { defaultModel: "kimi-k3", pricingUrl: "https://platform.moonshot.ai/docs/pricing/chat" }, authModes: ["oauth", "apikey"], hasOAuth: true, oauth: { clientId: "17e5f671-d194-4dfb-9706-5516cb48c098", deviceCodeUrl: "https://auth.kimi.com/api/oauth/device_authorization", tokenUrl: "https://auth.kimi.com/api/oauth/token", refreshUrl: "https://auth.kimi.com/api/oauth/token" } },
  kilocode: { id: "kilocode", alias: "kc", name: "Kilo Code", icon: "code", color: "#FF6B35", textIcon: "KC", website: "https://kilocode.ai", notice: { apiKeyUrl: "https://kilocode.ai", signupUrl: "https://kilocode.ai" }, authModes: ["oauth", "apikey"], hasOAuth: true },
  minimax: { id: "minimax", alias: "minimax", name: "Minimax Coding", icon: "memory", color: "#7C3AED", textIcon: "MM", website: "https://www.minimaxi.com", notice: { apiKeyUrl: "https://platform.minimaxi.com/user-center/basic-information/interface-key" }, serviceKinds: ["llm", "image", "imageToText", "webSearch", "tts"], searchViaChat: { defaultModel: "MiniMax-M2.7", pricingUrl: "https://www.minimaxi.com/document/price" }, ttsConfig: { baseUrl: "https://api.minimax.io/v1/t2a_v2", authType: "apikey", authHeader: "bearer", format: "minimax-tts", models: [{ id: "speech-2.8-hd", name: "Speech 2.8 HD" }, { id: "speech-2.8-turbo", name: "Speech 2.8 Turbo" }, { id: "speech-2.6-hd", name: "Speech 2.6 HD" }, { id: "speech-2.6-turbo", name: "Speech 2.6 Turbo" }] }, imageConfig: { baseUrl: "https://api.minimaxi.com/v1/images/generations" } },
  "minimax-cn": { id: "minimax-cn", alias: "minimax-cn", name: "Minimax (China)", icon: "memory", color: "#DC2626", textIcon: "MC", website: "https://www.minimaxi.com", notice: { apiKeyUrl: "https://platform.minimaxi.com/user-center/basic-information/interface-key" }, serviceKinds: ["llm", "tts"], ttsConfig: { baseUrl: "https://api.minimaxi.com/v1/t2a_v2", authType: "apikey", authHeader: "bearer", format: "minimax-tts", models: [{ id: "speech-2.8-hd", name: "Speech 2.8 HD" }, { id: "speech-2.8-turbo", name: "Speech 2.8 Turbo" }, { id: "speech-2.6-hd", name: "Speech 2.6 HD" }, { id: "speech-2.6-turbo", name: "Speech 2.6 Turbo" }] } },
  alicode: { id: "alicode", alias: "alicode", name: "Alibaba", icon: "cloud", color: "#FF6A00", textIcon: "ALi", website: "https://bailian.console.aliyun.com", notice: { apiKeyUrl: "https://bailian.console.aliyun.com/?apiKey=1" } },
  "alicode-intl": { id: "alicode-intl", alias: "alicode-intl", name: "Alibaba Intl", icon: "cloud", color: "#FF6A00", textIcon: "ALi", website: "https://modelstudio.console.alibabacloud.com", notice: { apiKeyUrl: "https://modelstudio.console.alibabacloud.com/?apiKey=1" } },
  "xiaomi-mimo": { id: "xiaomi-mimo", alias: "mimo", aliases: ["mimo-desktop", "xmd"], name: "Xiaomi MiMo", icon: "smart_toy", color: "#FF6900", textIcon: "XM", website: "https://xiaomimimo.com", notice: { apiKeyUrl: "https://platform.xiaomimimo.com/console/api-keys", signupUrl: "https://mimo.xiaomimimo.com/desktop/invite/" }, serviceKinds: ["llm", "tts"], ttsConfig: { baseUrl: "https://api.xiaomimimo.com/v1/chat/completions", authType: "apikey", authHeader: "bearer", format: "xiaomi-mimo-tts" }, authModes: ["oauth", "apikey"], hasOAuth: true, oauth: { custom: true, authorizeUrl: "https://platform.xiaomimimo.com/authorize", callbackParam: "u", kn: "mimocode" } },
  "xiaomi-tokenplan": { id: "xiaomi-tokenplan", alias: "xmtp", name: "Xiaomi MiMo (Token Plan)", icon: "smart_toy", color: "#FF6700", textIcon: "XT", website: "https://mimo.xiaomi.com", notice: { text: "Xiaomi MiMo Token Plan subscription (API key starts with tp-). Token Plan keys are cluster-specific — select the region matching your subscription.", apiKeyUrl: "https://mimo.xiaomi.com" }, hasProviderSpecificData: true, regions: [{ id: "sgp", label: "Singapore", baseUrl: "https://token-plan-sgp.xiaomimimo.com/v1" }, { id: "cn", label: "China", baseUrl: "https://token-plan-cn.xiaomimimo.com/v1" }, { id: "ams", label: "Europe", baseUrl: "https://token-plan-ams.xiaomimimo.com/v1" }], defaultRegion: "sgp" },
  "volcengine-ark": { id: "volcengine-ark", alias: "ark", name: "Volcengine Ark", icon: "cloud", color: "#1677FF", textIcon: "ARK", website: "https://ark.cn-beijing.volces.com", notice: { apiKeyUrl: "https://console.volcengine.com/ark/region:ark+cn-beijing/apiKey" } },
  openai: { id: "openai", alias: "openai", name: "OpenAI", icon: "auto_awesome", color: "#10A37F", textIcon: "OA", website: "https://platform.openai.com", notice: { apiKeyUrl: "https://platform.openai.com/api-keys" }, serviceKinds: ["llm", "embedding", "tts", "stt", "image", "imageToText", "webSearch"], thinkingConfig: THINKING_CONFIG.effort, searchViaChat: { defaultModel: "gpt-4o-mini", pricingUrl: "https://openai.com/api/pricing" }, ttsConfig: { baseUrl: "https://api.openai.com/v1/audio/speech", authType: "apikey", authHeader: "bearer", format: "openai", models: [{ id: "tts-1", name: "TTS-1" }, { id: "tts-1-hd", name: "TTS-1 HD" }, { id: "gpt-4o-mini-tts", name: "GPT-4o Mini TTS" }] }, sttConfig: { baseUrl: "https://api.openai.com/v1/audio/transcriptions", authType: "apikey", authHeader: "bearer", format: "openai", models: [{ id: "whisper-1", name: "Whisper 1" }, { id: "gpt-4o-transcribe", name: "GPT-4o Transcribe" }, { id: "gpt-4o-mini-transcribe", name: "GPT-4o Mini Transcribe" }] }, embeddingConfig: { baseUrl: "https://api.openai.com/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "text-embedding-3-small", name: "Text Embedding 3 Small", dimensions: 1536 }, { id: "text-embedding-3-large", name: "Text Embedding 3 Large", dimensions: 3072 }, { id: "text-embedding-ada-002", name: "Text Embedding Ada 002", dimensions: 1536 }] } },
  anthropic: { id: "anthropic", alias: "anthropic", name: "Anthropic", icon: "smart_toy", color: "#D97757", textIcon: "AN", website: "https://console.anthropic.com", notice: { apiKeyUrl: "https://console.anthropic.com/settings/keys" }, serviceKinds: ["llm", "imageToText"] },
  "opencode-go": { id: "opencode-go", alias: "ocg", name: "OpenCode Go", icon: "terminal", color: "#E87040", textIcon: "OC", website: "https://opencode.ai/auth", notice: { text: "OpenCode Go subscription: $5/mo (then $10/mo). Access to Kimi, GLM, Qwen, MiMo, MiniMax models.", apiKeyUrl: "https://opencode.ai/auth" } },
  azure: { id: "azure", alias: "azure", name: "Azure OpenAI", icon: "cloud", color: "#0078D4", textIcon: "AZ", website: "https://azure.microsoft.com/en-us/products/ai-services/openai-service", notice: { apiKeyUrl: "https://portal.azure.com/#view/Microsoft_Azure_ProjectOxford/CognitiveServicesHub/~/OpenAI" }, hasProviderSpecificData: true },

  deepseek: { id: "deepseek", alias: "ds", name: "DeepSeek", icon: "bolt", color: "#4D6BFE", textIcon: "DS", website: "https://deepseek.com", notice: { apiKeyUrl: "https://platform.deepseek.com/api_keys" } },
  groq: { id: "groq", alias: "groq", name: "Groq", icon: "speed", color: "#F55036", textIcon: "GQ", website: "https://groq.com", notice: { apiKeyUrl: "https://console.groq.com/keys" }, serviceKinds: ["llm", "imageToText", "stt"], sttConfig: { baseUrl: "https://api.groq.com/openai/v1/audio/transcriptions", authType: "apikey", authHeader: "bearer", format: "openai", models: [{ id: "whisper-large-v3", name: "Whisper Large v3" }, { id: "whisper-large-v3-turbo", name: "Whisper Large v3 Turbo" }, { id: "distil-whisper-large-v3-en", name: "Distil Whisper Large v3 EN" }] } },
  // xAI dual-auth lives under OAUTH_PROVIDERS (authModes: oauth+apikey) so it
  // is not double-listed on the API-key grid.
  mistral: { id: "mistral", alias: "mistral", name: "Mistral", icon: "air", color: "#FF7000", textIcon: "MI", website: "https://mistral.ai", notice: { apiKeyUrl: "https://console.mistral.ai/api-keys" }, serviceKinds: ["llm", "imageToText", "embedding"], embeddingConfig: { baseUrl: "https://api.mistral.ai/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "mistral-embed", name: "Mistral Embed", dimensions: 1024 }] } },
  perplexity: { id: "perplexity", alias: "pplx", name: "Perplexity", icon: "search", color: "#20808D", textIcon: "PP", website: "https://www.perplexity.ai", notice: { apiKeyUrl: "https://www.perplexity.ai/settings/api" }, serviceKinds: ["llm", "webSearch"], searchConfig: { baseUrl: "https://api.perplexity.ai/search", method: "POST", authType: "apikey", authHeader: "bearer", costPerQuery: 0.005, freeMonthlyQuota: 0, searchTypes: ["web"], defaultMaxResults: 5, maxMaxResults: 20, timeoutMs: 10000, cacheTTLMs: 300000 } },
  together: { id: "together", alias: "together", name: "Together AI", icon: "group_work", color: "#0F6FFF", textIcon: "TG", website: "https://www.together.ai", notice: { apiKeyUrl: "https://api.together.xyz/settings/api-keys" }, serviceKinds: ["llm", "embedding"], embeddingConfig: { baseUrl: "https://api.together.xyz/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "BAAI/bge-large-en-v1.5", name: "BGE Large EN v1.5", dimensions: 1024 }, { id: "togethercomputer/m2-bert-80M-8k-retrieval", name: "M2 BERT 80M 8K", dimensions: 768 }] } },
  fireworks: { id: "fireworks", alias: "fireworks", name: "Fireworks AI", icon: "local_fire_department", color: "#7B2EF2", textIcon: "FW", website: "https://fireworks.ai", notice: { apiKeyUrl: "https://fireworks.ai/account/api-keys" }, serviceKinds: ["llm", "embedding"], embeddingConfig: { baseUrl: "https://api.fireworks.ai/inference/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "nomic-ai/nomic-embed-text-v1.5", name: "Nomic Embed Text v1.5", dimensions: 768 }] } },
  cerebras: { id: "cerebras", alias: "cerebras", name: "Cerebras", icon: "memory", color: "#FF4F00", textIcon: "CB", website: "https://www.cerebras.ai", notice: { apiKeyUrl: "https://cloud.cerebras.ai/platform" } },
  cohere: { id: "cohere", alias: "cohere", name: "Cohere", icon: "hub", color: "#39594D", textIcon: "CO", website: "https://cohere.com", notice: { apiKeyUrl: "https://dashboard.cohere.com/api-keys" } },
  nebius: { id: "nebius", alias: "nebius", name: "Nebius AI", icon: "cloud", color: "#6C5CE7", textIcon: "NB", website: "https://nebius.com", notice: { apiKeyUrl: "https://studio.nebius.com/settings/api-keys" }, serviceKinds: ["llm", "embedding"], embeddingConfig: { baseUrl: "https://api.tokenfactory.nebius.com/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "Qwen/Qwen3-Embedding-8B", name: "Qwen3 Embedding 8B", dimensions: 4096 }] } },
  siliconflow: { id: "siliconflow", alias: "siliconflow", name: "SiliconFlow", icon: "cloud_queue", color: "#5B6EF5", textIcon: "SF", website: "https://cloud.siliconflow.com", notice: { apiKeyUrl: "https://cloud.siliconflow.com/account/ak" } },
  hyperbolic: { id: "hyperbolic", alias: "hyp", name: "Hyperbolic", icon: "bolt", color: "#00D4FF", textIcon: "HY", website: "https://hyperbolic.xyz", notice: { apiKeyUrl: "https://app.hyperbolic.xyz/settings" }, serviceKinds: ["llm", "tts"], ttsConfig: { baseUrl: "https://api.hyperbolic.xyz/v1/audio/generation", authType: "apikey", authHeader: "bearer", format: "hyperbolic", models: [{ id: "melo-tts", name: "Melo TTS" }] } },
  deepgram: { id: "deepgram", alias: "dg", name: "Deepgram", icon: "mic", color: "#13EF93", textIcon: "DG", website: "https://deepgram.com", notice: { text: "$200 free credit on signup (no card required). Aura-1: $0.015/1k chars, Aura-2: $0.030/1k chars (Pay-As-You-Go).", apiKeyUrl: "https://console.deepgram.com/api-keys" }, serviceKinds: ["stt", "imageToText", "tts"], ttsConfig: { baseUrl: "https://api.deepgram.com/v1/speak", authType: "apikey", authHeader: "token", format: "deepgram", models: [] }, sttConfig: { baseUrl: "https://api.deepgram.com/v1/listen", authType: "apikey", authHeader: "token", format: "deepgram", models: [{ id: "nova-3", name: "Nova 3" }, { id: "nova-2", name: "Nova 2" }, { id: "whisper-large", name: "Whisper Large" }] } },
  assemblyai: { id: "assemblyai", alias: "aai", name: "AssemblyAI", icon: "record_voice_over", color: "#0062FF", textIcon: "AA", website: "https://assemblyai.com", notice: { apiKeyUrl: "https://www.assemblyai.com/app/api-keys" }, serviceKinds: ["stt"], sttConfig: { baseUrl: "https://api.assemblyai.com/v2/transcript", authType: "apikey", authHeader: "bearer", format: "assemblyai", async: true, models: [{ id: "universal-3-pro", name: "Universal 3 Pro" }, { id: "universal-2", name: "Universal 2" }] } },
  nanobanana: { id: "nanobanana", alias: "nb", name: "NanoBanana API", icon: "extension", color: "#FFD700", textIcon: "🍌", website: "https://nanobananaapi.ai", notice: { text: "3rd-party proxy for Google Nano Banana (Gemini 2.5/3 Flash Image). For official, use Gemini provider.", apiKeyUrl: "https://nanobananaapi.ai/dashboard" }, serviceKinds: ["image"] },
  elevenlabs: { id: "elevenlabs", alias: "el", name: "ElevenLabs", icon: "record_voice_over", color: "#6C47FF", textIcon: "EL", website: "https://elevenlabs.io", notice: { apiKeyUrl: "https://elevenlabs.io/app/settings/api-keys" }, serviceKinds: ["tts", "stt"], ttsConfig: { baseUrl: "https://api.elevenlabs.io/v1/text-to-speech", authType: "apikey", authHeader: "xi-api-key", format: "elevenlabs", models: [{ id: "eleven_multilingual_v2", name: "Eleven Multilingual v2" }, { id: "eleven_turbo_v2_5", name: "Eleven Turbo v2.5" }] }, sttConfig: { baseUrl: "https://api.elevenlabs.io/v1/speech-to-text", authType: "apikey", authHeader: "xi-api-key", format: "elevenlabs-stt", models: [{ id: "scribe_v1", name: "Scribe v1" }, { id: "scribe_v2", name: "Scribe v2" }] } },
  cartesia: { id: "cartesia", alias: "cartesia", name: "Cartesia", icon: "spatial_audio", color: "#FF4F8B", textIcon: "CA", website: "https://cartesia.ai", notice: { apiKeyUrl: "https://play.cartesia.ai/keys" }, serviceKinds: ["tts"], hidden: true, ttsConfig: { baseUrl: "https://api.cartesia.ai/tts/bytes", authType: "apikey", authHeader: "x-api-key", format: "cartesia", models: [{ id: "sonic-2", name: "Sonic 2" }, { id: "sonic-3", name: "Sonic 3" }] } },
  playht: { id: "playht", alias: "playht", name: "PlayHT", icon: "play_circle", color: "#00B4D8", textIcon: "PH", website: "https://play.ht", notice: { apiKeyUrl: "https://play.ht/studio/api-access" }, serviceKinds: ["tts"], hidden: true, ttsConfig: { baseUrl: "https://api.play.ht/api/v2/tts/stream", authType: "apikey", authHeader: "playht", format: "playht", models: [{ id: "PlayDialog", name: "PlayDialog" }, { id: "Play3.0-mini", name: "Play 3.0 Mini" }] } },
  "local-device": { id: "local-device", alias: "local-device", name: "Local Device", icon: "speaker", color: "#64748B", textIcon: "LD", serviceKinds: ["tts"], noAuth: true, ttsConfig: { baseUrl: "local-device", authType: "none", authHeader: "none", format: "local-device", models: [] } },
  "google-tts": { id: "google-tts", alias: "google-tts", name: "Google TTS", icon: "record_voice_over", color: "#4285F4", textIcon: "GT", serviceKinds: ["tts"], noAuth: true, ttsConfig: { baseUrl: "google-tts", authType: "none", authHeader: "none", format: "google-tts", models: [] } },
  "edge-tts": { id: "edge-tts", alias: "edge-tts", name: "Edge TTS", icon: "record_voice_over", color: "#0078D4", textIcon: "ET", serviceKinds: ["tts"], noAuth: true, ttsConfig: { baseUrl: "edge-tts", authType: "none", authHeader: "none", format: "edge-tts", models: [] } },
  coqui: { id: "coqui", alias: "coqui", name: "Coqui TTS", icon: "record_voice_over", color: "#10B981", textIcon: "CQ", website: "https://github.com/coqui-ai/TTS", serviceKinds: ["tts"], hidden: true, noAuth: true, ttsConfig: { baseUrl: "http://localhost:5002/api/tts", authType: "none", authHeader: "none", format: "coqui", models: [{ id: "tts_models/en/ljspeech/tacotron2-DDC", name: "Tacotron2 DDC (LJSpeech)" }] } },
  tortoise: { id: "tortoise", alias: "tortoise", name: "Tortoise TTS", icon: "record_voice_over", color: "#7C3AED", textIcon: "TT", website: "https://github.com/neonbjb/tortoise-tts", serviceKinds: ["tts"], hidden: true, noAuth: true, ttsConfig: { baseUrl: "http://localhost:5000/api/tts", authType: "none", authHeader: "none", format: "tortoise", models: [{ id: "tortoise-v2", name: "Tortoise v2" }] } },
  inworld: { id: "inworld", alias: "inworld", name: "Inworld TTS", icon: "record_voice_over", color: "#FF6B6B", textIcon: "IW", website: "https://inworld.ai", notice: { text: "Free tier: 40 minutes/month TTS. Paid: TTS-1.5 Mini $0.01/min ($15/1M chars), TTS-1.5 Max $0.025/min ($30/1M chars). 270+ voices, 15 languages.", apiKeyUrl: "https://platform.inworld.ai/api-keys" }, serviceKinds: ["tts"], ttsConfig: { baseUrl: "https://api.inworld.ai/tts/v1/voice", authType: "apikey", authHeader: "basic", format: "inworld", models: [{ id: "inworld-tts-1.5-mini", name: "Inworld TTS 1.5 Mini ($0.01/min)" }, { id: "inworld-tts-1.5-max", name: "Inworld TTS 1.5 Max ($0.025/min)" }] } },
  "voyage-ai": { id: "voyage-ai", alias: "voyage", name: "Voyage AI", icon: "data_array", color: "#0EA5E9", textIcon: "VG", website: "https://www.voyageai.com", notice: { apiKeyUrl: "https://dash.voyageai.com/api-keys" }, serviceKinds: ["embedding"], embeddingConfig: { baseUrl: "https://api.voyageai.com/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "voyage-3-large", name: "Voyage 3 Large", dimensions: 1024 }, { id: "voyage-3.5", name: "Voyage 3.5", dimensions: 1024 }, { id: "voyage-3.5-lite", name: "Voyage 3.5 Lite", dimensions: 1024 }, { id: "voyage-code-3", name: "Voyage Code 3", dimensions: 1024 }, { id: "voyage-finance-2", name: "Voyage Finance 2", dimensions: 1024 }, { id: "voyage-law-2", name: "Voyage Law 2", dimensions: 1024 }, { id: "voyage-multilingual-2", name: "Voyage Multilingual 2", dimensions: 1024 }] } },
  sdwebui: { id: "sdwebui", alias: "sdwebui", name: "SD WebUI", icon: "brush", color: "#FF7043", textIcon: "SD", website: "https://github.com/AUTOMATIC1111/stable-diffusion-webui", serviceKinds: ["image"] },
  comfyui: { id: "comfyui", alias: "comfyui", name: "ComfyUI", icon: "account_tree", color: "#4CAF50", textIcon: "CF", website: "https://github.com/comfyanonymous/ComfyUI", serviceKinds: ["image"] },
  huggingface: { id: "huggingface", alias: "hf", name: "HuggingFace", icon: "face", color: "#FFD21E", textIcon: "HF", website: "https://huggingface.co", notice: { apiKeyUrl: "https://huggingface.co/settings/tokens", text: "Runs through the Inference Providers router. Image and speech models are billed by the provider selected per model." }, serviceKinds: ["image", "stt"], hiddenKinds: ["tts"], imageConfig: { baseUrl: "https://router.huggingface.co", method: "POST", authType: "apikey", authHeader: "bearer" }, sttConfig: { baseUrl: "https://router.huggingface.co/hf-inference/models", authType: "apikey", authHeader: "bearer", format: "huggingface-asr", models: [{ id: "openai/whisper-large-v3", name: "Whisper Large v3 (HF)" }, { id: "openai/whisper-large-v3-turbo", name: "Whisper Large v3 Turbo (HF)" }] } },
  blackbox: { id: "blackbox", alias: "bb", name: "Blackbox AI", icon: "smart_toy", color: "#5B5FEF", textIcon: "BB", website: "https://blackbox.ai", notice: { apiKeyUrl: "https://www.blackbox.ai/api-management" }, serviceKinds: ["llm"] },
  chutes: { id: "chutes", alias: "ch", name: "Chutes AI", icon: "water_drop", color: "#ffffffff", textIcon: "CH", website: "https://chutes.ai", notice: { apiKeyUrl: "https://chutes.ai/app/api" } },
  // 9router v0.5.111 registry/ollama-local.js — Phonon TTS family + local
  // embedding families on the same daemon. API key is optional (local
  // server); a configured key is sent as Bearer on both endpoints.
  "ollama-local": { id: "ollama-local", alias: "ollama-local", name: "Ollama Local", icon: "cloud", color: "#ffffffff", textIcon: "OL", website: "https://ollama.com", serviceKinds: ["llm", "tts", "embedding", "systemone"], ttsConfig: { baseUrl: "http://localhost:11434/v1/audio/speech", authType: "apikey", authHeader: "bearer", format: "openai", models: [{ id: "phonon:latest", name: "Phonon (Latest)" }, { id: "phonon", name: "Phonon" }, { id: "phonon:multilingual", name: "Phonon Multilingual" }, { id: "phonon:40m-multilingual", name: "Phonon 40M Multilingual" }, { id: "phonon:en", name: "Phonon English" }, { id: "phonon:31m-en", name: "Phonon 31M English" }, { id: "phonon:40m-en", name: "Phonon 40M English" }, { id: "phonon:de", name: "Phonon German" }, { id: "phonon:40m-de", name: "Phonon 40M German" }, { id: "phonon:es", name: "Phonon Spanish" }, { id: "phonon:40m-es", name: "Phonon 40M Spanish" }, { id: "phonon:fr", name: "Phonon French" }, { id: "phonon:40m-fr", name: "Phonon 40M French" }, { id: "phonon:pt", name: "Phonon Portuguese" }, { id: "phonon:40m-pt", name: "Phonon 40M Portuguese" }] }, embeddingConfig: { baseUrl: "http://localhost:11434/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "nomic-embed-text", name: "Nomic Embed Text", dimensions: 768 }, { id: "nomic-embed-text-v2-moe", name: "Nomic Embed Text v2 MoE", dimensions: 768 }, { id: "qwen3-embedding", name: "Qwen3 Embedding", dimensions: 4096 }, { id: "bge-m3", name: "BGE M3", dimensions: 1024 }, { id: "bge-large", name: "BGE Large", dimensions: 1024 }, { id: "mxbai-embed-large", name: "mxbai Embed Large", dimensions: 1024 }, { id: "embeddinggemma", name: "EmbeddingGemma", dimensions: 768 }, { id: "embeddinggemma-2", name: "EmbeddingGemma 2", dimensions: 768 }, { id: "all-minilm", name: "All-MiniLM", dimensions: 384 }, { id: "snowflake-arctic-embed", name: "Snowflake Arctic Embed", dimensions: 1024 }, { id: "snowflake-arctic-embed2", name: "Snowflake Arctic Embed 2", dimensions: 1024 }, { id: "granite-embedding", name: "Granite Embedding", dimensions: 384 }, { id: "paraphrase-multilingual", name: "Paraphrase Multilingual", dimensions: 768 }, { id: "laya", name: "Laya", dimensions: 1024 }] } },
  "vertex-partner": { id: "vertex-partner", alias: "vxp", name: "Vertex Partner", icon: "cloud", color: "#34A853", textIcon: "VP", website: "https://cloud.google.com/vertex-ai/generative-ai/docs/partner-models/use-partner-models", notice: { apiKeyUrl: "https://console.cloud.google.com/iam-admin/serviceaccounts" } },
  tavily: { id: "tavily", alias: "tavily", name: "Tavily", icon: "search", color: "#5B21B6", textIcon: "TV", website: "https://tavily.com", notice: { apiKeyUrl: "https://app.tavily.com/home" }, serviceKinds: ["webSearch", "webFetch"], searchConfig: { baseUrl: "https://api.tavily.com/search", method: "POST", authType: "apikey", authHeader: "bearer", costPerQuery: 0.008, freeMonthlyQuota: 1000, searchTypes: ["web", "news"], defaultMaxResults: 5, maxMaxResults: 20, timeoutMs: 10000, cacheTTLMs: 300000 }, fetchConfig: { baseUrl: "https://api.tavily.com/extract", method: "POST", authType: "apikey", authHeader: "bearer", costPerQuery: 0.008, freeMonthlyQuota: 1000, formats: ["markdown", "text"], maxCharacters: 100000, timeoutMs: 15000 } },
  "brave-search": { id: "brave-search", alias: "brave", name: "Brave Search", icon: "travel_explore", color: "#FB542B", textIcon: "BR", website: "https://brave.com/search/api", notice: { apiKeyUrl: "https://api-dashboard.search.brave.com/app/keys" }, serviceKinds: ["webSearch"], searchConfig: { baseUrl: "https://api.search.brave.com/res/v1", method: "GET", authType: "apikey", authHeader: "x-subscription-token", costPerQuery: 0.005, freeMonthlyQuota: 1000, searchTypes: ["web", "news"], defaultMaxResults: 5, maxMaxResults: 20, timeoutMs: 10000, cacheTTLMs: 300000 } },
  serper: { id: "serper", alias: "serper", name: "Serper", icon: "search", color: "#4F46E5", textIcon: "SP", website: "https://serper.dev", notice: { apiKeyUrl: "https://serper.dev/api-key" }, serviceKinds: ["webSearch"], searchConfig: { baseUrl: "https://google.serper.dev", method: "POST", authType: "apikey", authHeader: "x-api-key", costPerQuery: 0.001, freeMonthlyQuota: 2500, searchTypes: ["web", "news"], defaultMaxResults: 5, maxMaxResults: 100, timeoutMs: 10000, cacheTTLMs: 300000 } },
  serpingapi: { id: "serpingapi", alias: "sping", name: "SerpingAPI", icon: "search", color: "#0EA5E9", textIcon: "SG", website: "https://serpingapi.com", notice: { apiKeyUrl: "https://serpingapi.com" }, serviceKinds: ["webSearch"], searchConfig: { baseUrl: "https://api.serpingapi.com", method: "POST", authType: "apikey", authHeader: "x-api-key", costPerQuery: 0.00245, freeMonthlyQuota: 1000, searchTypes: ["web"], defaultMaxResults: 5, maxMaxResults: 100, timeoutMs: 10000, cacheTTLMs: 300000 } },
  exa: { id: "exa", alias: "exa", name: "Exa", icon: "manage_search", color: "#2563EB", textIcon: "EX", website: "https://exa.ai", notice: { apiKeyUrl: "https://dashboard.exa.ai/api-keys" }, serviceKinds: ["webSearch", "webFetch"], searchConfig: { baseUrl: "https://api.exa.ai/search", method: "POST", authType: "apikey", authHeader: "x-api-key", costPerQuery: 0.007, freeMonthlyQuota: 1000, searchTypes: ["web", "news"], defaultMaxResults: 5, maxMaxResults: 100, timeoutMs: 10000, cacheTTLMs: 300000 }, fetchConfig: { baseUrl: "https://api.exa.ai/contents", method: "POST", authType: "apikey", authHeader: "x-api-key", costPerQuery: 0.001, freeMonthlyQuota: 1000, formats: ["text", "markdown"], maxCharacters: 100000, timeoutMs: 15000 } },
  searxng: { id: "searxng", alias: "searxng", name: "SearXNG", icon: "saved_search", color: "#3B82F6", textIcon: "SX", website: "https://docs.searxng.org", serviceKinds: ["webSearch"], noAuth: true, searchConfig: { baseUrl: "http://localhost:8888/search", method: "GET", authType: "none", authHeader: "none", costPerQuery: 0, freeMonthlyQuota: 999999, searchTypes: ["web", "news"], defaultMaxResults: 5, maxMaxResults: 50, timeoutMs: 10000, cacheTTLMs: 180000 } },
  "google-pse": { id: "google-pse", alias: "gpse", name: "Google PSE", icon: "search", color: "#4285F4", textIcon: "GP", website: "https://programmablesearchengine.google.com", notice: { apiKeyUrl: "https://programmablesearchengine.google.com/controlpanel/create" }, serviceKinds: ["webSearch"], searchConfig: { baseUrl: "https://www.googleapis.com/customsearch/v1", method: "GET", authType: "apikey", authHeader: "key", costPerQuery: 0.005, freeMonthlyQuota: 3000, searchTypes: ["web", "news"], defaultMaxResults: 5, maxMaxResults: 10, timeoutMs: 10000, cacheTTLMs: 300000 } },
  linkup: { id: "linkup", alias: "linkup", name: "Linkup", icon: "link", color: "#0EA5E9", textIcon: "LK", website: "https://linkup.so", notice: { apiKeyUrl: "https://app.linkup.so/api-keys" }, serviceKinds: ["webSearch"], searchConfig: { baseUrl: "https://api.linkup.so/v1/search", method: "POST", authType: "apikey", authHeader: "bearer", costPerQuery: 0.005, freeMonthlyQuota: 1000, searchTypes: ["web"], defaultMaxResults: 5, maxMaxResults: 50, timeoutMs: 10000, cacheTTLMs: 300000 } },
  searchapi: { id: "searchapi", alias: "searchapi", name: "SearchAPI", icon: "search", color: "#0EA5A4", textIcon: "SA", website: "https://www.searchapi.io", notice: { apiKeyUrl: "https://www.searchapi.io/dashboard" }, serviceKinds: ["webSearch"], searchConfig: { baseUrl: "https://www.searchapi.io/api/v1/search", method: "GET", authType: "apikey", authHeader: "api_key", costPerQuery: 0.004, freeMonthlyQuota: 100, searchTypes: ["web", "news"], defaultMaxResults: 5, maxMaxResults: 100, timeoutMs: 10000, cacheTTLMs: 300000 } },
  youcom: { id: "youcom", alias: "youcom", name: "You.com Search", icon: "search", color: "#7C3AED", textIcon: "YC", website: "https://you.com", notice: { apiKeyUrl: "https://api.you.com" }, serviceKinds: ["webSearch"], searchConfig: { baseUrl: "https://ydc-index.io/v1/search", method: "GET", authType: "apikey", authHeader: "x-api-key", costPerQuery: 0.005, freeMonthlyQuota: 0, searchTypes: ["web", "news"], defaultMaxResults: 5, maxMaxResults: 100, timeoutMs: 10000, cacheTTLMs: 300000 } },
  firecrawl: { id: "firecrawl", alias: "firecrawl", name: "Firecrawl", icon: "local_fire_department", color: "#F59E0B", textIcon: "FC", website: "https://firecrawl.dev", notice: { apiKeyUrl: "https://www.firecrawl.dev/app/api-keys" }, serviceKinds: ["webFetch"], fetchConfig: { baseUrl: "https://api.firecrawl.dev/v1/scrape", method: "POST", authType: "apikey", authHeader: "bearer", costPerQuery: 0.002, freeMonthlyQuota: 500, formats: ["markdown", "html", "text"], maxCharacters: 200000, timeoutMs: 30000 } },
  tinyfish: { id: "tinyfish", alias: "tinyfish", name: "TinyFish", icon: "search", color: "#FF6700", textIcon: "TF", website: "https://www.tinyfish.ai", notice: { apiKeyUrl: "https://agent.tinyfish.ai/api-keys" }, serviceKinds: ["webSearch", "webFetch"], searchConfig: { baseUrl: "https://api.search.tinyfish.ai", method: "GET", authType: "apikey", authHeader: "x-api-key", costPerQuery: 0, searchTypes: ["web", "news", "research_paper"], defaultMaxResults: 5, maxMaxResults: 10, timeoutMs: 10000 }, fetchConfig: { baseUrl: "https://api.fetch.tinyfish.ai", method: "POST", authType: "apikey", authHeader: "x-api-key", costPerQuery: 0, formats: ["markdown", "html"], maxCharacters: 100000, timeoutMs: 150000 } },
  tokenharbor: { id: "tokenharbor", alias: "tokenharbor", aliases: ["th", "thh"], name: "Token Harbor", icon: "anchor", color: "#0F766E", textIcon: "TH", website: "https://tokenharbor.ai", notice: { text: "OpenAI-compatible aggregator. One API key reaches every model, billed per-token from a prepaid wallet. Model ids are bare (e.g. claude-opus-5.5, gpt-6-astra, deepseek-v4.1-flash:free) and are fetched live from the provider.", apiKeyUrl: "https://tokenharbor.ai/dashboard" }, serviceKinds: ["llm"], passthroughModels: true, modelsFetcher: { url: "https://tokenharbor.ai/v1/models", type: "openai" } },
  "fal-ai": { id: "fal-ai", alias: "fal", name: "Fal.ai", icon: "image", color: "#2563EB", textIcon: "FL", website: "https://fal.ai", notice: { apiKeyUrl: "https://fal.ai/dashboard/keys" }, serviceKinds: ["image"], imageConfig: { baseUrl: "https://api.fal.ai/v1/models?limit=1", method: "GET", authType: "apikey", authHeader: "key" } },
  "stability-ai": { id: "stability-ai", alias: "stability", name: "Stability AI", icon: "image", color: "#8B5CF6", textIcon: "SA", website: "https://stability.ai", notice: { apiKeyUrl: "https://platform.stability.ai/account/keys" }, serviceKinds: ["image"], imageConfig: { baseUrl: "https://api.stability.ai/v1/user/account", method: "GET", authType: "apikey", authHeader: "bearer" } },
  "black-forest-labs": { id: "black-forest-labs", alias: "bfl", name: "Black Forest Labs", icon: "image", color: "#111827", textIcon: "BF", website: "https://blackforestlabs.ai", notice: { apiKeyUrl: "https://api.bfl.ai" }, serviceKinds: ["image"], imageConfig: { baseUrl: "https://api.bfl.ai/v1/get_result?id=ping", method: "GET", authType: "apikey", authHeader: "x-key" } },
  recraft: { id: "recraft", alias: "recraft", name: "Recraft", icon: "image", color: "#EC4899", textIcon: "RC", website: "https://recraft.ai", notice: { apiKeyUrl: "https://www.recraft.ai/profile/api" }, serviceKinds: ["image"], imageConfig: { baseUrl: "https://external.api.recraft.ai/v1/users/me", method: "GET", authType: "apikey", authHeader: "bearer" } },
  topaz: { id: "topaz", alias: "topaz", name: "Topaz", icon: "image", color: "#059669", textIcon: "TP", website: "https://topazlabs.com", notice: { apiKeyUrl: "https://topazlabs.com/account" }, serviceKinds: ["image"] },
  runwayml: { id: "runwayml", alias: "runway", name: "Runway ML", icon: "movie", color: "#000000", textIcon: "RW", website: "https://runwayml.com", notice: { apiKeyUrl: "https://dev.runwayml.com" }, serviceKinds: ["image", "video"], imageConfig: { baseUrl: "https://api.dev.runwayml.com/v1/organization", method: "GET", authType: "apikey", authHeader: "bearer", extraHeaders: { "X-Runway-Version": "2024-11-06" } } },
  "aws-polly": { id: "aws-polly", alias: "polly", name: "AWS Polly", icon: "record_voice_over", color: "#FF9900", textIcon: "PL", website: "https://aws.amazon.com/polly/", notice: { text: "Use AWS Secret Access Key as API key; set providerSpecificData.accessKeyId and optional region.", apiKeyUrl: "https://console.aws.amazon.com/iam/home#/security_credentials" }, serviceKinds: ["tts"], hasProviderSpecificData: true, ttsConfig: { baseUrl: "https://polly.{region}.amazonaws.com/v1/speech", authType: "apikey", authHeader: "aws-sigv4", format: "aws-polly", models: [{ id: "standard", name: "Standard" }, { id: "neural", name: "Neural" }, { id: "long-form", name: "Long-form" }, { id: "generative", name: "Generative" }] } },
  "jina-ai": { id: "jina-ai", alias: "jina", name: "Jina AI", icon: "blur_on", color: "#2563EB", textIcon: "JA", website: "https://jina.ai", notice: { text: "10M free tokens on signup (non-commercial), no credit card required.", apiKeyUrl: "https://jina.ai/?sui=apikey" }, serviceKinds: ["embedding"], embeddingConfig: { baseUrl: "https://api.jina.ai/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [{ id: "jina-embeddings-v3", name: "Jina Embeddings v3", dimensions: 1024 }, { id: "jina-embeddings-v2-base-en", name: "Jina Embeddings v2 Base EN", dimensions: 768 }, { id: "jina-embeddings-v2-base-code", name: "Jina Embeddings v2 Base Code", dimensions: 768 }] } },
  "jina-reader": { id: "jina-reader", alias: "jina", name: "Jina Reader", icon: "menu_book", color: "#000000", textIcon: "JR", website: "https://jina.ai/reader", notice: { apiKeyUrl: "https://jina.ai/?sui=apikey" }, serviceKinds: ["webFetch"], fetchConfig: { baseUrl: "https://r.jina.ai", method: "POST", authType: "apikey", authHeader: "bearer", costPerQuery: 0, freeMonthlyQuota: 1000000, formats: ["markdown", "text", "html"], maxCharacters: 200000, timeoutMs: 30000 } },
  agentrouter: { id: "agentrouter", alias: "ar", name: "AgentRouter", icon: "alt_route", color: "#6366F1", textIcon: "AR", website: "https://agentrouter.org", notice: { apiKeyUrl: "https://agentrouter.org" } },
  aimlapi: { id: "aimlapi", alias: "aiml", name: "AIML API", icon: "model_training", color: "#0EA5E9", textIcon: "AM", website: "https://aimlapi.com", notice: { apiKeyUrl: "https://aimlapi.com" } },
  modal: { id: "modal", alias: "modal", name: "Modal", icon: "cloud", color: "#22C55E", textIcon: "MD", website: "https://modal.com", notice: { apiKeyUrl: "https://modal.com", text: "Per-deployment provider: set providerSpecificData.baseUrl to your https://<workspace>--<app>.modal.run URL (OpenAI-compatible /v1). Modal has no shared endpoint." }, hasProviderSpecificData: true },
  reka: { id: "reka", alias: "reka", name: "Reka", icon: "psychology", color: "#8B5CF6", textIcon: "RK", website: "https://reka.ai", notice: { apiKeyUrl: "https://platform.reka.ai" } },
  nlpcloud: { id: "nlpcloud", alias: "nlpc", name: "NLP Cloud", icon: "cloud", color: "#3B82F6", textIcon: "NC", website: "https://nlpcloud.com", notice: { apiKeyUrl: "https://nlpcloud.com", text: "Chatbot API (api.nlpcloud.io/v1/gpu/<model>/chatbot, Authorization: Token). Model is the NLP Cloud model name; no streaming or tools upstream. Audio: speech-t5 TTS (voices woman/man) and whisper ASR." }, serviceKinds: ["llm", "tts", "stt"], ttsConfig: { baseUrl: "https://api.nlpcloud.io/v1/gpu/speech-t5/speech-synthesis", authType: "apikey", authHeader: "token", format: "nlpcloud", models: [{ id: "speech-t5", name: "Speech T5 (NLP Cloud)" }] }, sttConfig: { baseUrl: "https://api.nlpcloud.io/v1/gpu/whisper/asr", authType: "apikey", authHeader: "token", format: "nlpcloud", models: [{ id: "whisper", name: "Whisper (NLP Cloud)" }] } },
  bazaarlink: { id: "bazaarlink", alias: "bzl", name: "BazaarLink", icon: "storefront", color: "#F59E0B", textIcon: "BZ", website: "https://bazaarlink.ai", notice: { apiKeyUrl: "https://bazaarlink.ai" } },
  completions: { id: "completions", alias: "comp", name: "Completions", icon: "auto_fix_high", color: "#10B981", textIcon: "CM", website: "https://completions.me", notice: { apiKeyUrl: "https://completions.me" } },
  enally: { id: "enally", alias: "en", name: "Enally", icon: "smart_toy", color: "#EC4899", textIcon: "EN", website: "https://enally.in", notice: { apiKeyUrl: "https://ai.enally.in", text: "Keys are domain-whitelisted: set providerSpecificData.origin to the registered domain. Sent as X-API-Key + Origin to the action-based chat API." }, hasProviderSpecificData: true },
  freetheai: { id: "freetheai", alias: "fta", name: "FreeTheAI", icon: "volunteer_activism", color: "#14B8A6", textIcon: "FA", website: "https://freetheai.xyz", notice: { apiKeyUrl: "https://freetheai.xyz" } },
  llm7: { id: "llm7", alias: "llm7", name: "LLM7", icon: "psychology", color: "#7C3AED", textIcon: "L7", website: "https://llm7.io", notice: { apiKeyUrl: "https://llm7.io" } },
  kluster: { id: "kluster", alias: "kl", name: "Kluster", icon: "hub", color: "#0284C7", textIcon: "KL", website: "https://kluster.ai", notice: { apiKeyUrl: "https://kluster.ai" } },
  predibase: { id: "predibase", alias: "pb", name: "Predibase", icon: "model_training", color: "#6366F1", textIcon: "PB", website: "https://predibase.com", notice: { apiKeyUrl: "https://app.predibase.com", text: "Per-deployment inference: set providerSpecificData.deployment (or baseUrl); model carries the adapter id." }, hasProviderSpecificData: true },
  bytez: { id: "bytez", alias: "btz", name: "Bytez", icon: "code", color: "#1D4ED8", textIcon: "BT", website: "https://bytez.com", notice: { apiKeyUrl: "https://bytez.com" } },
  morph: { id: "morph", alias: "morph", name: "Morph", icon: "auto_awesome", color: "#A855F7", textIcon: "MR", website: "https://morphllm.com", notice: { apiKeyUrl: "https://morphllm.com" } },
  longcat: { id: "longcat", alias: "lc", name: "LongCat", icon: "pets", color: "#F97316", textIcon: "LC", website: "https://longcat.chat", notice: { apiKeyUrl: "https://longcat.chat" } },
  puter: { id: "puter", alias: "puter", name: "Puter", icon: "cloud", color: "#2563EB", textIcon: "PT", website: "https://puter.com", notice: { apiKeyUrl: "https://puter.com" } },
  uncloseai: { id: "uncloseai", alias: "uca", name: "UncloseAI", icon: "lock_open", color: "#64748B", textIcon: "UA", website: "https://unturf.com", noAuth: true },
  scaleway: { id: "scaleway", alias: "scw", name: "Scaleway", icon: "cloud", color: "#4F0599", textIcon: "SC", website: "https://scaleway.com", notice: { apiKeyUrl: "https://console.scaleway.com/iam/api-keys" } },
  sambanova: { id: "sambanova", alias: "sn", name: "SambaNova", icon: "memory", color: "#FF6600", textIcon: "SN", website: "https://sambanova.ai", notice: { apiKeyUrl: "https://cloud.sambanova.ai" } },
  nscale: { id: "nscale", alias: "ns", name: "Nscale", icon: "scale", color: "#059669", textIcon: "NS", website: "https://nscale.com", notice: { apiKeyUrl: "https://console.nscale.com" } },
  baseten: { id: "baseten", alias: "bt", name: "Baseten", icon: "hub", color: "#1D4ED8", textIcon: "BT", website: "https://baseten.co", notice: { apiKeyUrl: "https://app.baseten.co/settings/api-keys" } },
  publicai: { id: "publicai", alias: "pai", name: "PublicAI", icon: "public", color: "#10B981", textIcon: "PA", website: "https://publicai.co", notice: { apiKeyUrl: "https://publicai.co" } },
  "nous-research": { id: "nous-research", alias: "nous", name: "Nous Research", icon: "science", color: "#7C3AED", textIcon: "NR", website: "https://nousresearch.com", notice: { apiKeyUrl: "https://nousresearch.com" } },
  // Canonical Nous Research provider — dual auth (Portal OAuth device-code +
  // inference API key). `nous-research` above stays as the legacy alias entry.
  nous: { id: "nous", alias: "nous", name: "Nous Research", icon: "science", color: "#7C3AED", textIcon: "NR", website: "https://nousresearch.com", notice: { apiKeyUrl: "https://portal.nousresearch.com", signupUrl: "https://portal.nousresearch.com", text: "Free tier: text models with zero pricing and >=200k context. OAuth device-code login or Portal API key." }, serviceKinds: ["llm", "imageToText"], authModes: ["oauth", "apikey"], hasOAuth: true, passthroughModels: true },
  // 9router registry/muse.js — Meta Model API, dual auth: Muse Code
  // subscription via Meta account device-code OAuth (mints an LLM|… key) or
  // a pay-as-you-go Model API key from dev.meta.ai.
  muse: { id: "muse", alias: "muse", aliases: ["muse-ai", "meta-model-api", "muse-code", "muse-subscription"], name: "Muse (Meta Model API)", icon: "auto_awesome", color: "#0866FF", textIcon: "MU", website: "https://muse.ai", notice: { text: "Sign in with your Meta account (Muse Code subscription) or paste a Model API key from dev.meta.ai. Subscription keys are minted per account; Meta may train on contributor-tier data.", apiKeyUrl: "https://dev.meta.ai", signupUrl: "https://muse.ai" }, serviceKinds: ["llm"], authModes: ["oauth", "apikey"], hasOAuth: true, passthroughModels: true },
  "api-airforce": { id: "api-airforce", alias: "af", name: "API Airforce", icon: "air", color: "#6366F1", textIcon: "AF", website: "https://api.airforce", notice: { apiKeyUrl: "https://api.airforce" } },
  "kilo-gateway": { id: "kilo-gateway", alias: "kgw", name: "Kilo Gateway", icon: "gateway", color: "#FF6B35", textIcon: "KG", website: "https://kilo.ai", notice: { apiKeyUrl: "https://kilo.ai" } },
  bluesminds: { id: "bluesminds", alias: "bm", name: "Bluesminds", icon: "psychology", color: "#3B82F6", textIcon: "BM", website: "https://bluesminds.com", notice: { apiKeyUrl: "https://bluesminds.com" } },
  poolside: { id: "poolside", alias: "poolside", name: "Poolside", icon: "pool", color: "#14B8A6", textIcon: "PO", website: "https://poolside.ai", notice: { apiKeyUrl: "https://poolside.ai" } },
  tencent: { id: "tencent", alias: "hunyuan", name: "Tencent Hunyuan", icon: "cloud", color: "#06B6D4", textIcon: "TH", website: "https://cloud.tencent.com", notice: { apiKeyUrl: "https://console.cloud.tencent.com" } },
  baidu: { id: "baidu", alias: "qianfan", name: "Baidu Qianfan", icon: "cloud", color: "#2563EB", textIcon: "BQ", website: "https://qianfan.cloud.baidu.com", notice: { apiKeyUrl: "https://console.bce.baidu.com" } },
  modelscope: { id: "modelscope", alias: "ms", name: "ModelScope", icon: "hub", color: "#FF6A00", textIcon: "MS", website: "https://modelscope.cn", notice: { apiKeyUrl: "https://modelscope.cn/my/myaccesstoken", text: "Free tier: 500 RPD per model, 2,000 RPD total. Alibaba account or Chinese phone required." } },
  aion: { id: "aion", alias: "aion", name: "Aion Labs", icon: "science", color: "#7C3AED", textIcon: "AL", website: "https://www.aionlabs.ai", notice: { apiKeyUrl: "https://www.aionlabs.ai/pricing", text: "Free tier: Daily token allowance. No credit card required." } },
  // 9router registry/agnes.js (commit 06112c1): OpenAI-compatible gateway,
  // free API credits on sign-up, bearer or x-api-key auth.
  agnes: { id: "agnes", alias: "agnes", aliases: ["agnes-ai"], name: "Agnes AI", icon: "auto_awesome", color: "#7C3AED", textIcon: "AG", website: "https://agnes-ai.com", notice: { apiKeyUrl: "https://platform.agnes-ai.com", text: "OpenAI-compatible gateway from Agnes AI, offering free API credits on sign-up. Accepts a bearer token or an x-api-key header." }, passthroughModels: true },
  // 9router registry/dahl.js: Gonka inference node; the live catalogue is
  // public, so modelsFetcher works without a key.
  dahl: { id: "dahl", alias: "dahl", aliases: ["dahl-inference"], name: "Dahl Inference", icon: "hub", color: "#1E40AF", textIcon: "DH", website: "https://dahl.global", notice: { apiKeyUrl: "https://dahl.global/dashboard", text: "OpenAI-compatible Gonka inference node. Small, fixed catalogue (GLM-5.3-Flash, DeepSeek-V4-Flash, MiniMax-M2.7) at a flat per-token rate." }, passthroughModels: true, modelsFetcher: { url: "https://inference.dahl.global/v1/models", type: "openai" } },
  // 9router registry/atria.js: Atria Dawn (AtomInnoLab) research preview.
  atria: { id: "atria", alias: "atria", aliases: ["atria-asi"], name: "Atria Dawn", icon: "flare", color: "#C2410C", textIcon: "AD", website: "https://atria-asi.ai", notice: { apiKeyUrl: "https://api.atria-asi.ai/dashboard", text: "OpenAI-compatible endpoint from Atria Dawn (AtomInnoLab). Currently a research preview offering a single text model, Atria-Dawn-Preview." }, passthroughModels: true },
  // 9router registry/bai.js: B.AI gateway; large rotating catalogue fetched live.
  bai: { id: "bai", alias: "bai", aliases: ["b-ai"], name: "B.AI", icon: "account_balance", color: "#0369A1", textIcon: "BA", website: "https://b.ai", notice: { apiKeyUrl: "https://b.ai", text: "OpenAI-compatible gateway with one of the larger catalogues here. Accepts a bearer token or an x-api-key header. Model ids are fetched live from the provider." }, passthroughModels: true, modelsFetcher: { url: "https://api.b.ai/v1/models", type: "openai" } },
  ai21: { id: "ai21", alias: "ai21", name: "AI21 Labs", icon: "psychology", color: "#2563EB", textIcon: "AI", website: "https://www.ai21.com", notice: { apiKeyUrl: "https://studio.ai21.com", text: "$10 free credit for 3 months (3-month expiry). Jamba models with 256K context." } },
  "ovhcloud": { id: "ovhcloud", alias: "ovh", name: "OVHcloud AI Endpoints", icon: "cloud", color: "#1289CD", textIcon: "OVH", website: "https://www.ovhcloud.com", notice: { apiKeyUrl: "https://endpoints.ai.cloud.ovh.net/", text: "Free tier: 2 RPM anonymous, 400 RPM with auth. Registration required." } },
  commandcode: { id: "commandcode", alias: "commandcode", name: "Command Code", icon: "smart_toy", color: "#000000", textIcon: "CC", website: "https://commandcode.ai", notice: { text: "Use your CommandCode CLI API key (starts with user_...) from ~/.commandcode/auth.json or commandcode.ai/studio.", apiKeyUrl: "https://commandcode.ai/studio" } },
  mmf: { id: "mmf", alias: "mmf", name: "MMF", icon: "hub", color: "#6366F1", textIcon: "MF", hidden: true, noAuth: true },
  featherless: { id: "featherless", alias: "featherless", name: "Featherless", icon: "flutter_dash", color: "#111827", textIcon: "FL", website: "https://featherless.ai", notice: { apiKeyUrl: "https://featherless.ai/account/api-keys" } },
  runcrate: { id: "runcrate", alias: "runcrate", aliases: ["rc"], name: "Runcrate", icon: "terminal", color: "#1A2B79", textIcon: "RC", website: "https://www.runcrate.ai/inference/free", notice: { apiKeyUrl: "https://www.runcrate.ai/dashboard/api-keys" } },
  sensenova: { id: "sensenova", alias: "sensenova", name: "SenseNova", icon: "auto_awesome", color: "#5B5CE2", textIcon: "SN", website: "https://token.sensenova.cn", notice: { apiKeyUrl: "https://token.sensenova.cn" }, thinkingConfig: { options: ["none", "low", "medium", "high", "max"], defaultMode: "high" }, serviceKinds: ["llm", "image", "imageToText"], imageConfig: { baseUrl: "https://token.sensenova.cn/v1/images/generations" }, modelsFetcher: { url: "https://token.sensenova.cn/v1/models", type: "openai" } },
  // Mirror of crates/providers/providers.json (sensenova-intl, synthetic):
  // both were in the Rust registry with no UI metadata. sensenova-intl is
  // the international (.ai) endpoint of the sensenova entry above, so its
  // thinking config mirrors it (both registry entries carry the same
  // reasoningAliasFields quirk) and its models URL is the registry
  // validateUrl verbatim. Image kinds/config were NOT copied from the
  // sibling — no registry evidence the .ai endpoint serves images yet.
  // synthetic is an OpenAI-compatible gateway (api.synthetic.new); only
  // registry-grounded fields are listed (no models URL or key-issue URL
  // is known). Kept in sync by web/scripts/check-provider-catalog.mjs.
  "sensenova-intl": { id: "sensenova-intl", alias: "sensenova-intl", name: "SenseNova Intl", icon: "auto_awesome", color: "#5B5CE2", textIcon: "SN", website: "https://token.sensenova.ai", notice: { apiKeyUrl: "https://token.sensenova.ai" }, thinkingConfig: { options: ["none", "low", "medium", "high", "max"], defaultMode: "high" }, serviceKinds: ["llm"], modelsFetcher: { url: "https://token.sensenova.ai/v1/models", type: "openai" } },
  synthetic: { id: "synthetic", alias: "synthetic", name: "Synthetic", icon: "auto_awesome", color: "#6366F1", textIcon: "SY", website: "https://synthetic.new", serviceKinds: ["llm"] },
  "ollama-search": { id: "ollama-search", alias: "ollama-search", name: "Ollama Search", icon: "cloud", color: "#ffffff", textIcon: "OL", website: "https://ollama.com", notice: { text: "Web search via Ollama Cloud subscription. Reuses the API key from the Ollama (chat) provider.", apiKeyUrl: "https://ollama.com/settings/keys" }, serviceKinds: ["webSearch"], searchConfig: { baseUrl: "https://ollama.com/api/web_search", method: "POST", authType: "apikey", authHeader: "bearer", costPerQuery: 0, freeMonthlyQuota: 1000, searchTypes: ["web"], defaultMaxResults: 5, maxMaxResults: 10, timeoutMs: 10000, cacheTTLMs: 300000 } },
  xquik: { id: "xquik", alias: "xquik", name: "Xquik", icon: "tag", color: "#5C3327", textIcon: "XQ", website: "https://docs.xquik.com/api-reference/x/search-tweets", notice: { apiKeyUrl: "https://xquik.com", text: "Searches public X posts. Billing uses 1 Xquik credit per returned post." }, serviceKinds: ["webSearch"], searchConfig: { baseUrl: "https://xquik.com/api/v1/x/tweets/search", method: "GET", authType: "apikey", authHeader: "x-api-key", searchTypes: ["x"], defaultMaxResults: 5, maxMaxResults: 100, timeoutMs: 10000, cacheTTLMs: 60000 } },
  "fish-audio": { id: "fish-audio", alias: "fish", name: "Fish Audio", icon: "record_voice_over", color: "#1E9BF0", textIcon: "FA", website: "https://fish.audio", notice: { apiKeyUrl: "https://fish.audio/app/api-keys/" }, serviceKinds: ["tts"], ttsConfig: { baseUrl: "https://api.fish.audio/v1/tts", authType: "apikey", authHeader: "bearer", format: "fish-audio", models: [{ id: "s2.1-pro-free", name: "S2.1 Pro Free" }, { id: "s2.1-pro", name: "S2.1 Pro" }, { id: "s2-pro", name: "S2 Pro" }, { id: "s1", name: "S1" }] } },
  "perplexity-agent": { id: "perplexity-agent", alias: "perplexity-agent", name: "Perplexity Agent", icon: "travel_explore", color: "#20808D", textIcon: "PA", website: "https://www.perplexity.ai", notice: { text: "Perplexity Agent API exposes GPT, Claude, Gemini, Grok, GLM, Kimi, and Sonar models through one OpenAI-compatible Responses API.", apiKeyUrl: "https://www.perplexity.ai/settings/api" }, serviceKinds: ["llm", "webSearch"], searchViaChat: { defaultModel: "perplexity/sonar", pricingUrl: "https://docs.perplexity.ai/docs/agent-api/models" }, passthroughModels: true, modelsFetcher: { url: "https://api.perplexity.ai/v1/models", type: "openai" } },
  "alims-intl": { id: "alims-intl", alias: "alims-intl", name: "Alibaba Studio", icon: "cloud", color: "#FF6A00", textIcon: "ALi", website: "https://modelstudio.console.alibabacloud.com", notice: { apiKeyUrl: "https://modelstudio.console.alibabacloud.com/?apiKey=1" } },
  "alitp-intl": { id: "alitp-intl", alias: "alitp-intl", name: "Alibaba Token Plan", icon: "cloud", color: "#FF6A00", textIcon: "ATP", website: "https://www.alibabacloud.com/campaign/ai-landing-page-token", notice: { apiKeyUrl: "https://modelstudio.console.alibabacloud.com/?apiKey=1" } },
  venice: { id: "venice", alias: "venice", name: "Venice AI", icon: "shield", color: "#DC2626", textIcon: "VE", website: "https://venice.ai", notice: { text: "OpenAI-compatible. Private inference + uncensored models (Venice Uncensored, GLM, Qwen, DeepSeek, Llama).", apiKeyUrl: "https://venice.ai/settings/api" }, serviceKinds: ["llm", "embedding", "image"], embeddingConfig: { baseUrl: "https://api.venice.ai/api/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [] }, imageConfig: { baseUrl: "https://api.venice.ai/api/v1/images/generations", method: "POST", authType: "apikey", authHeader: "bearer" }, passthroughModels: true, modelsFetcher: { url: "https://api.venice.ai/api/v1/models", type: "openai" } },
  "vercel-ai-gateway": { id: "vercel-ai-gateway", alias: "vercel-ai-gateway", name: "Vercel AI Gateway", icon: "deployed_code", color: "#111827", textIcon: "VG", website: "https://vercel.com/ai-gateway", notice: { text: "Unified OpenAI-compatible endpoint from Vercel. Use your AI Gateway API key, then pick models with provider/model IDs like anthropic/claude-sonnet-4.6 or openai/gpt-5.4.", apiKeyUrl: "https://vercel.com/dashboard/~/ai-gateway" }, serviceKinds: ["llm", "embedding", "image", "imageToText", "webSearch"], embeddingConfig: { baseUrl: "https://ai-gateway.vercel.sh/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [] }, imageConfig: { baseUrl: "https://ai-gateway.vercel.sh/v1/images/generations", method: "POST", authType: "apikey", authHeader: "bearer" }, searchViaChat: { defaultModel: "openai/gpt-4o-mini", pricingUrl: "https://vercel.com/docs/ai-gateway/pricing" }, passthroughModels: true, modelsFetcher: { url: "https://ai-gateway.vercel.sh/v1/models", type: "openai" } },
  "selfhosted-embedding": { id: "selfhosted-embedding", alias: "selfhosted-embedding", name: "Self-hosted Embedding", icon: "cloud", color: "#ffffffff", textIcon: "SE", website: "https://github.com/ggml-org/llama.cpp", notice: { text: "Set providerSpecificData.baseUrl to the OpenAI base URL, e.g. http://host:8080/v1 — /embeddings is appended. The API key is not checked by local servers; any value works." }, serviceKinds: ["embedding"], embeddingConfig: { baseUrl: "http://localhost:8080/v1/embeddings", authType: "apikey", authHeader: "bearer", models: [] } },
  "selfhosted-stt": { id: "selfhosted-stt", alias: "selfhosted-stt", name: "Self-hosted STT", icon: "cloud", color: "#ffffffff", textIcon: "ST", website: "https://github.com/ggml-org/whisper.cpp", notice: { text: "Set providerSpecificData.baseUrl to the full transcriptions URL, e.g. http://host:8080/v1/audio/transcriptions. The API key is not checked by local servers; any value works." }, serviceKinds: ["stt"], sttConfig: { baseUrl: "http://localhost:8080/v1/audio/transcriptions", authType: "apikey", authHeader: "bearer", format: "openai", models: [] } },
  "selfhosted-tts": { id: "selfhosted-tts", alias: "selfhosted-tts", name: "Self-hosted TTS", icon: "cloud", color: "#ffffffff", textIcon: "TT", website: "https://github.com/remsky/Kokoro-FastAPI", notice: { text: "Set providerSpecificData.baseUrl to the server root, e.g. http://host:8080 — /v1/audio/speech is appended. The API key is not checked by local servers; any value works." }, serviceKinds: ["tts"], ttsConfig: { baseUrl: "http://localhost:8880", authType: "apikey", authHeader: "bearer", format: "openai-speech", models: [] } },
  // 9router registry/bedrock.js — AWS Bedrock, SigV4. Two credential forms:
  // SSO/profile (fill Profile + Region, leave the API key empty, run
  // `aws sso login --profile <name>`) or static keys (AWS secret access key
  // as the API key, key id in Access Key ID, Session Token for ASIA… keys).
  bedrock: { id: "bedrock", alias: "br", aliases: ["aws-bedrock"], name: "AWS Bedrock", icon: "cloud", color: "#FF9900", textIcon: "BR", website: "https://aws.amazon.com/bedrock/", notice: { text: "Two ways to authenticate. SSO / profile (recommended): fill in Profile and Region, leave the API key empty, then run `aws sso login --profile <name>` — credentials refresh automatically. Static keys: put the AWS secret access key in the API Key field and the key id in Access Key ID, adding Session Token if they are temporary (ASIA…) keys. A profile, if set, takes precedence over static keys.", apiKeyUrl: "https://console.aws.amazon.com/iam/home#/security_credentials" }, serviceKinds: ["llm"], hasProviderSpecificData: true, credentialForm: "aws", apiKeyOptionalWith: "profile", passthroughModels: true },
  // 9router registry/bedrock-xai.js — xAI Grok on AWS Bedrock, same
  // credential story, OpenAI Chat Completions wire format.
  "bedrock-xai": { id: "bedrock-xai", alias: "brx", aliases: ["bedrock-grok"], name: "AWS Bedrock (xAI)", icon: "cloud", color: "#FF9900", textIcon: "BX", website: "https://aws.amazon.com/bedrock/", notice: { text: "xAI Grok models hosted on AWS Bedrock. Authenticate exactly like the AWS Bedrock provider: fill in Profile and Region and leave the API key empty, then run `aws sso login --profile <name>`; or use static keys with the AWS secret access key as the API key. Note Grok is a reasoning model and spends output budget thinking before it answers — a small max_tokens returns finish_reason \"length\" with empty content, so allow a few thousand tokens.", apiKeyUrl: "https://console.aws.amazon.com/iam/home#/security_credentials" }, serviceKinds: ["llm"], hasProviderSpecificData: true, credentialForm: "aws", apiKeyOptionalWith: "profile", passthroughModels: true },
  // 9router registry/v1m.js: System One (Jev) calibrated decision engine —
  // served only on POST /v1/systemone, never on the chat endpoint.
  v1m: { id: "v1m", alias: "v1m", aliases: ["systemone", "jev"], name: "v1m (System One)", icon: "psychology", color: "#6366F1", textIcon: "V1", website: "https://v1m.ir", notice: { apiKeyUrl: "https://v1m.ir", text: "v1m System One calibrated decision engine. Fast probabilistic evaluations over state and questions." }, serviceKinds: ["systemone"], hasProviderSpecificData: true },
  // 9router registry/nace.js (v0.5.112): Nace Drex decision models on the
  // System One protocol — drex-max (accepts a top-level `images` array) and
  // text-only drex-v2.0. `drex` is the public model prefix alias.
  nace: { id: "nace", alias: "nace", aliases: ["drex"], name: "Nace Drex", icon: "psychology", color: "#1D1D16", textIcon: "DX", website: "https://console.nace.ai", notice: { apiKeyUrl: "https://console.nace.ai/dashboard/api-keys", text: "Drex decision models on the System One protocol (noul / choice / score questions, calibrated probabilities). drex-max also accepts a top-level `images` array; drex-v2.0 is text-only. Paste a console.nace.ai API key (sent as a Bearer token)." }, serviceKinds: ["systemone"], hasProviderSpecificData: true },
  // 9router registry/veoaifree-web.js — no-auth free media generator
  // (image + video). Backend lists it in API_KEY_PROVIDERS
  // (src/server/api/mod.rs) and short-circuits validation as no-auth.
  "veoaifree-web": { id: "veoaifree-web", alias: "veo-free", name: "Veo AI Free Web", icon: "movie", color: "#EA4335", textIcon: "VF", website: "https://veoaifree.com", notice: { text: "No credentials needed — veoaifree.com free tier (about 6 requests/hour per IP)" }, noAuth: true, serviceKinds: ["image", "video"] },
};

// Web Cookie Providers (use browser session cookie instead of API key)
export const WEB_COOKIE_PROVIDERS: Record<string, Provider> = {
  "grok-web": { id: "grok-web", alias: "gw", name: "Grok Web (Subscription)", icon: "auto_awesome", color: "#1DA1F2", textIcon: "GW", website: "https://grok.com", authType: "cookie", authHint: "Paste your sso= cookie value from grok.com", passthroughModels: true, serviceKinds: ["llm"] },
  "perplexity-web": { id: "perplexity-web", alias: "pw", name: "Perplexity Web (Pro/Max)", icon: "search", color: "#20808D", textIcon: "PW", website: "https://www.perplexity.ai", authType: "cookie", authHint: "Paste your __Secure-next-auth.session-token cookie value from perplexity.ai", serviceKinds: ["llm"] },
  "deepseek-web": { id: "deepseek-web", alias: "ds-web", name: "DeepSeek Web", icon: "auto_awesome", color: "#4D6BFE", textIcon: "DS", website: "https://chat.deepseek.com", authType: "cookie", authHint: "Paste your userToken from DeepSeek localStorage (DevTools → Application → Local Storage → chat.deepseek.com → userToken)", serviceKinds: ["llm"] },
  // 9router registry/uc-web.js + registry/chatgpt-web.js — web-cookie
  // providers. Backend accepts both via is_web_cookie_provider
  // (src/server/api/mod.rs) and probes them in provider_validate.rs.
  "uc-web": { id: "uc-web", alias: "uc", name: "UC Web", icon: "explicit", color: "#F43F5E", textIcon: "UC", website: "https://uncensored.com", authType: "cookie", authHint: "Paste your full uncensored.com Cookie header (must include the __client cookie) from a logged-in session — image + video are un-metered on the web plan", serviceKinds: ["image", "video"] },
  "chatgpt-web": { id: "chatgpt-web", alias: "chatgpt-web", aliases: ["cg"], name: "ChatGPT Web", icon: "auto_awesome", color: "#10A37F", textIcon: "CG", website: "https://chatgpt.com", authType: "cookie", authHint: "Paste your chatgpt.com cookie header containing __Secure-next-auth.session-token (or a full Playwright storage-state JSON)", serviceKinds: ["image"] },
  // Mirror of crates/providers/providers.json + crates/auth web-login config
  // (login_url / token_sources): these two web-cookie providers were in the
  // Rust registry and WEB_LOGIN_PROVIDERS but had no UI metadata, so the
  // dashboard could not list them. Kept in sync by
  // web/scripts/check-provider-catalog.mjs.
  "gemini-web": { id: "gemini-web", alias: "gemini-web", name: "Gemini Web", icon: "auto_awesome", color: "#4285F4", textIcon: "GE", website: "https://gemini.google.com", authType: "cookie", authHint: "Paste your __Secure-1PSID cookie value from gemini.google.com", serviceKinds: ["llm"] },
  "muse-web": { id: "muse-web", alias: "muse-web", name: "Muse Web", icon: "auto_awesome", color: "#7C3AED", textIcon: "MU", website: "https://muse.ai", authType: "cookie", authHint: "Paste your hatch_sess cookie value from muse.ai", serviceKinds: ["llm"] },
};

// Media provider kinds — each kind maps to a route and endpoint config
export const MEDIA_PROVIDER_KINDS: MediaProviderKind[] = [
  { id: "embedding",   label: "Embedding",      icon: "data_array",        endpoint: { method: "POST", path: "/v1/embeddings" } },
  { id: "image",       label: "Text to Image",  icon: "brush",             endpoint: { method: "POST", path: "/v1/images/generations" } },
  { id: "imageToText", label: "Image to Text",  icon: "image_search",      endpoint: { method: "POST", path: "/v1/chat/completions" } },
  { id: "tts",         label: "Text To Speech", icon: "record_voice_over", endpoint: { method: "POST", path: "/v1/audio/speech" } },
  { id: "stt",         label: "STT",            icon: "mic",               endpoint: { method: "POST", path: "/v1/audio/transcriptions" } },
  { id: "webSearch",   label: "Web Search",     icon: "travel_explore",    endpoint: { method: "POST", path: "/v1/search" } },
  { id: "webFetch",    label: "Web Fetch",      icon: "language",          endpoint: { method: "POST", path: "/v1/web/fetch" } },
  { id: "video",       label: "Video",          icon: "movie",             endpoint: { method: "POST", path: "/v1/videos/generations" } },
  { id: "music",       label: "Music",          icon: "music_note",        endpoint: { method: "POST", path: "/v1/audio/music" } },
  // 9router MEDIA_PROVIDER_KINDS — System One (Jev) decision models.
  { id: "systemone",   label: "System One",     icon: "psychology",        endpoint: { method: "POST", path: "/v1/systemone" } },
];

export const OPENAI_COMPATIBLE_PREFIX = "openai-compatible-";
export const ANTHROPIC_COMPATIBLE_PREFIX = "anthropic-compatible-";
export const CUSTOM_EMBEDDING_PREFIX = "custom-embedding-";

export function isOpenAICompatibleProvider(providerId: string): boolean {
  return typeof providerId === "string" && providerId.startsWith(OPENAI_COMPATIBLE_PREFIX);
}

export function isAnthropicCompatibleProvider(providerId: string): boolean {
  return typeof providerId === "string" && providerId.startsWith(ANTHROPIC_COMPATIBLE_PREFIX);
}

export function isCustomEmbeddingProvider(providerId: string): boolean {
  return typeof providerId === "string" && providerId.startsWith(CUSTOM_EMBEDDING_PREFIX);
}

// All providers (combined)
export const AI_PROVIDERS: Record<string, Provider> = { ...FREE_PROVIDERS, ...FREE_TIER_PROVIDERS, ...OAUTH_PROVIDERS, ...APIKEY_PROVIDERS, ...WEB_COOKIE_PROVIDERS };

// Free-tier limitations per provider. Sourced from the awesome-freellm-apis
// directory (github.com/open-free-llm-api) and freellmapi.co, verified
// 2026-08-27. Rate limits are provider-reported and may change; treat as a
// planning guide, not a contract. Attached to each provider below so the
// dashboard can surface caps/caveats on the provider page.
export const FREE_TIER_INFO: Record<string, FreeTierInfo> = {
  nvidia: {
    accessModel: "Permanent free tier",
    creditCard: "phone",
    rateLimit: "Up to 40 RPM (varies by model)",
    maxContext: "1M tokens",
    freeModels: 126,
    productionAllowed: false,
    caveats: [
      "NVIDIA Developer Program membership required (phone verification).",
      "Trial ToS scopes usage to evaluation/prototyping, not production.",
      "Rate limit replaced depleting trial credits (verified June 2026).",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  modelscope: {
    accessModel: "Permanent free tier",
    creditCard: "registration",
    rateLimit: "2,000 RPD total; ≤500 RPD per model",
    maxContext: "1M tokens",
    freeModels: 58,
    productionAllowed: true,
    caveats: [
      "Alibaba account or Chinese phone number required.",
      "Per-model quota is ~500 RPD; total shared 2,000 RPD.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  "cloudflare-ai": {
    accessModel: "Permanent free tier",
    creditCard: "none",
    rateLimit: "10K neurons/day (shared)",
    maxContext: "10M tokens (varies by model)",
    freeModels: 40,
    productionAllowed: true,
    caveats: [
      "Requires a Cloudflare API token and Account ID.",
      "Neuron-based metering is shared across your account, not per model.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  openrouter: {
    accessModel: "Renewable credits",
    creditCard: "registration",
    rateLimit: "Free tier: ~200 RPD; +$10 top-up → 1,000 RPD",
    maxContext: "1M tokens",
    freeModels: 28,
    productionAllowed: true,
    caveats: [
      "Free tier is rate-limited to ~200 requests/day.",
      "Anthropic models need a one-time $10 top-up to unlock.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  gemini: {
    accessModel: "Permanent free tier",
    creditCard: "none",
    rateLimit: "15 RPM, 1,500 RPD (gemini-3.6-flash)",
    maxContext: "1M tokens",
    freeModels: 17,
    productionAllowed: true,
    caveats: [
      "Gemini 3.5 Flash-Lite is more generous: 30 RPM, 1,500 RPD.",
      "Quotas apply per API key via AI Studio.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  ollama: {
    accessModel: "Permanent free tier",
    creditCard: "registration",
    rateLimit: "Session/weekly limits (~5–10M tokens/mo)",
    maxContext: "1M tokens",
    freeModels: 13,
    productionAllowed: false,
    caveats: [
      "1 cloud model at a time; limits reset every 5h & 7d.",
      "Pro $20/mo · Max $100/mo for heavier use.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  vertex: {
    accessModel: "Trial credits",
    creditCard: "required",
    rateLimit: "Limited by $300 new-account credit",
    maxContext: "1M tokens",
    productionAllowed: false,
    caveats: [
      "New Google Cloud accounts get $300 free credits (card required).",
      "Needs GCP project + Service Account with Vertex AI API enabled.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  github: {
    accessModel: "Permanent free tier",
    creditCard: "none",
    rateLimit: "Rate-limited (see GitHub Models)",
    maxContext: "1M tokens",
    freeModels: 16,
    productionAllowed: true,
    caveats: [
      "Sign in with a GitHub account (no card).",
      "Rate limits are applied per model family.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  "opencode-zen": {
    accessModel: "Permanent free tier",
    creditCard: "registration",
    rateLimit: "Rate-limited (see OpenCode Zen)",
    maxContext: "1M tokens",
    freeModels: 12,
    productionAllowed: true,
    caveats: ["OpenCode account required (registration)."],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  kilocode: {
    accessModel: "Permanent free tier",
    creditCard: "none",
    rateLimit: "~200 req/hr",
    maxContext: "1M tokens",
    freeModels: 12,
    productionAllowed: true,
    caveats: ["Kilo Code account (free) grants gateway access."],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  aion: {
    accessModel: "Permanent free tier",
    creditCard: "registration",
    rateLimit: "15 RPM, 20K TPD",
    maxContext: "131K tokens",
    freeModels: 7,
    productionAllowed: true,
    caveats: [
      "Aion Labs account required (registration, no card).",
      "Daily token allowance resets each day.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  agnes: {
    accessModel: "Permanent free tier",
    creditCard: "registration",
    rateLimit: "30 RPM",
    maxContext: "256K tokens",
    freeModels: 5,
    productionAllowed: true,
    caveats: [
      "Registration required (platform.agnes-ai.com).",
      "5 free models available; image model at 4K context.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  ai21: {
    accessModel: "Trial credits",
    creditCard: "registration",
    rateLimit: "Limited by $10 / 3-month credit",
    maxContext: "256K tokens",
    freeModels: 2,
    productionAllowed: false,
    caveats: [
      "$10 free credit for 3 months (expires after 3 months).",
      "Jamba models with 256K context.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  ovhcloud: {
    accessModel: "Permanent free tier",
    creditCard: "registration",
    rateLimit: "2 RPM anonymous · 400 RPM with auth",
    maxContext: "262K tokens",
    freeModels: 14,
    productionAllowed: true,
    caveats: [
      "Registration required; anonymous access limited to 2 RPM.",
      "Authenticated requests raise the limit to ~400 RPM.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  groq: {
    accessModel: "Permanent free tier",
    creditCard: "none",
    rateLimit: "30 RPM, 14,400 RPD (varies by model)",
    maxContext: "262K tokens",
    freeModels: 12,
    productionAllowed: true,
    caveats: [
      "No credit card required. Free, no-credit-card developer tier gated only by rate limits.",
      "Llama models (incl. Llama 3.1 70B, Llama 4 Scout) plus Whisper. Qwen/Kimi on paid plans.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  mistral: {
    accessModel: "Permanent free tier",
    creditCard: "none",
    rateLimit: "~30 RPM (varies by model); ~1 RPS on mistral-medium-3.5-128b",
    maxContext: "256K tokens",
    freeModels: 12,
    productionAllowed: true,
    caveats: [
      "No credit card required. Includes open-mistral-7b, open-mixtral-8x7b, and the Mistral free tier.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  llm7: {
    accessModel: "Permanent free tier",
    creditCard: "none",
    rateLimit: "30 RPM (120 RPM with token auth)",
    maxContext: "1M tokens",
    freeModels: 16,
    productionAllowed: true,
    caveats: [
      "No credit card required. Free tier covers DeepSeek, GPT-OSS, Qwen, and GPT-4o Mini. Anonymous = 30 RPM; authenticated = 120 RPM.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  sambanova: {
    accessModel: "Permanent free tier",
    creditCard: "registration",
    rateLimit: "20 RPM, 20 RPD, 200K TPD",
    maxContext: "128K tokens",
    freeModels: 4,
    productionAllowed: true,
    caveats: [
      "Registration required (no card). Daily token allowance resets each day.",
      "Models: DeepSeek-V3.1, DeepSeek-V3.2 Preview, MiniMax-M2.7, Llama-3.3 70B.",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
  kiro: {
    accessModel: "Permanent free tier",
    creditCard: "none",
    rateLimit: "50 credits/month (open-weight models + Claude Sonnet 4.5); upgrades start at $20/mo",
    maxContext: "1M tokens",
    freeModels: 12,
    productionAllowed: false,
    caveats: [
      "Free tier: 50 credits/month, no card for social/AWS Builder ID sign-up.",
      "Access to open-weight models (Qwen3 Coder Next, DeepSeek 3.2, MiniMax M2.1) and Claude Sonnet 4.5, subject to rate limits.",
      "Not available in AWS GovCloud (US).",
    ],
    lastVerified: "2026-08-27",
    source: "https://kiro.dev/pricing/",
  },
  huggingface: {
    accessModel: "Permanent free tier",
    creditCard: "none",
    rateLimit: "~few hundred requests/hour (rate-limited; PRO $9/mo for higher limits)",
    maxContext: "Varies by model",
    freeModels: 7,
    productionAllowed: false,
    caveats: [
      "No credit card required. Serverless Inference API is free, rate-limited per user.",
      "Thousands of open models available; popular free models include Llama, Qwen, and Gemma variants.",
      "Higher rate limits / longer contexts require a PRO subscription ($9/mo) or dedicated Inference Endpoints (paid).",
    ],
    lastVerified: "2026-08-27",
    source: "https://github.com/open-free-llm-api/awesome-freellm-apis",
  },
};

// Attach the free-tier flag + limitations to every provider that has limit data
// (decoupled from FREE_TIER_PROVIDER_IDS so adding limits never changes the
// dashboard's free-tier categorization / green-dot filter). AI_PROVIDERS
// entries are the same object references as the source maps.
for (const id of Object.keys(FREE_TIER_INFO)) {
  const provider = AI_PROVIDERS[id];
  const info = FREE_TIER_INFO[id];
  if (provider && info) {
    provider.freeTier = true;
    provider.freeTierInfo = info;
  }
}

// Auth methods
export const AUTH_METHODS: Record<string, AuthMethod> = {
  oauth: { id: "oauth", name: "OAuth", icon: "lock" },
  apikey: { id: "apikey", name: "API Key", icon: "key" },
  cookie: { id: "cookie", name: "Browser Cookie", icon: "cookie" },
};

// Helper: Get provider by alias (also matches `aliases` extras, e.g. xmd → xiaomi-mimo)
export function getProviderByAlias(alias: string): Provider | null {
  for (const provider of Object.values(AI_PROVIDERS)) {
    if (provider.alias === alias || provider.id === alias || provider.aliases?.includes(alias)) {
      return provider;
    }
  }
  return null;
}

// Helper: Get provider ID from alias
export function resolveProviderId(aliasOrId: string): string {
  const provider = getProviderByAlias(aliasOrId);
  return provider?.id || aliasOrId;
}

// Helper: Get alias from provider ID
export function getProviderAlias(providerId: string): string {
  const provider = AI_PROVIDERS[providerId];
  return provider?.alias || providerId;
}

// Alias to ID mapping (for quick lookup; includes `aliases` extras when present)
export const ALIAS_TO_ID: Record<string, string> = Object.values(AI_PROVIDERS).reduce((acc, p) => {
  acc[p.alias] = p.id;
  for (const a of p.aliases || []) {
    if (!(a in acc)) acc[a] = p.id;
  }
  return acc;
}, {} as Record<string, string>);

// ID to Alias mapping
export const ID_TO_ALIAS: Record<string, string> = Object.values(AI_PROVIDERS).reduce((acc, p) => {
  acc[p.id] = p.alias;
  return acc;
}, {} as Record<string, string>);

// Helper: Get providers by service kind (e.g. "tts", "embedding", "image")
// Providers without serviceKinds default to ["llm"]
export function getProvidersByKind(kind: ServiceKind): Provider[] {
  return Object.values(AI_PROVIDERS).filter((p) => {
    const kinds = p.serviceKinds ?? ["llm"];
    if (!kinds.includes(kind)) return false;
    if (p.hidden) return false; // globally hidden
    if (p.hiddenKinds?.includes(kind)) return false; // hidden for specific kind
    return true;
  });
}

// Providers that support usage/quota API
export const USAGE_SUPPORTED_PROVIDERS: string[] = [
  "claude",
  "antigravity",
  "kiro",
  "github",
  "codex",
  "kimi",
  "kimi-coding",
  "deepseek",
  "ollama",
  "gemini-cli",
  "grok-cli",
  "glm",
  "glm-cn",
  "minimax",
  "minimax-cn",
];

// Subset that uses apikey auth (still surfaced on quota page)
export const USAGE_APIKEY_PROVIDERS: string[] = [
  "glm",
  "glm-cn",
  "minimax",
  "minimax-cn",
  "kimi",
  "deepseek",
];

// Providers whose dashboard exposes an "Import catalog" button — mirrors
// src/server/api/provider_models.rs supports_models_discovery.
export const SUPPORTS_MODELS_DISCOVERY: string[] = [
  "openai",
  "openrouter",
  "anthropic",
  "claude",
  "gemini",
  "gemini-cli",
  "nvidia",
  "llm7",
  "deepseek",
  "groq",
  "xai",
  "mistral",
  "perplexity",
  "together",
  "fireworks",
  "cerebras",
  "cohere",
  "nebius",
  "siliconflow",
  "hyperbolic",
  "ollama",
  "opencode-zen",
  "codex",
  "antigravity",
  "github",
  "qwen",
  "qoder",
  "qoder-cn",
  "alicode",
  "alicode-intl",
  "volcengine-ark",
  "byteplus",
  "nanobanana",
  "chutes",
  "assemblyai",
  "aimlapi",
  "modal",
  "reka",
  "kluster",
  "morph",
  "longcat",
  "scaleway",
  "sambanova",
  "nscale",
  "baseten",
  "runcrate",
  "sensenova",
  "nous",
  "nous-research",
  "glhf",
  "kilocode",
  "modelscope",
  "aion",
  "agnes",
  "atria",
  "bai",
  "dahl",
  "ai21",
  "ovhcloud",
  "tokenharbor",
  "minimax-code",
  "minimax-code-global",
];
