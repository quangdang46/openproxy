// Shared TypeScript types for the OpenProxy Astro dashboard

// Theme types
export type Theme = "light" | "dark" | "system";

// Provider types
export interface Provider {
  id: string;
  alias: string;
  /** Extra lookup aliases (e.g. xiaomi-mimo: mimo-desktop, xmd). */
  aliases?: string[];
  name: string;
  icon: string;
  color: string;
  textIcon?: string;
  website?: string;
  notice?: {
    text?: string;
    signupUrl?: string;
    apiKeyUrl?: string;
  };
  deprecated?: boolean;
  deprecationNotice?: string;
  noAuth?: boolean;
  passthroughModels?: boolean;
  modelsFetcher?: {
    url: string;
    type: string;
  };
  serviceKinds?: ServiceKind[];
  ttsConfig?: TTSConfig;
  sttConfig?: STTConfig;
  embeddingConfig?: EmbeddingConfig;
  thinkingConfig?: ThinkingConfig;
  kindNotice?: Record<string, string>;
  hasProviderSpecificData?: boolean;
  /**
   * Credential form variant (9router registry `credentialForm`). `"aws"`
   * renders the AWS credential section: Profile / Region / Access Key ID /
   * Session Token, with the API-key field repurposed as the secret access
   * key (omittable in profile mode — see `apiKeyOptionalWith`).
   */
  credentialForm?: "aws";
  /**
   * providerSpecificData field that stands in for an API key (9router
   * `apiKeyOptionalWith`). When set and that field is present, the API key
   * input is optional.
   */
  apiKeyOptionalWith?: string;
  searchViaChat?: SearchViaChatConfig;
  hidden?: boolean;
  hiddenKinds?: ServiceKind[];
  /** Display sort weight (lower first). Mirrors 9router registry priority. */
  priority?: number;
  authType?: "oauth" | "apikey" | "cookie";
  /**
   * When a provider supports more than one auth path (e.g. xAI OAuth + API key),
   * list every allowed mode. Dual providers also appear in OAUTH_PROVIDERS and
   * may still live in APIKEY_PROVIDERS for catalog/list grouping.
   */
  authModes?: Array<"oauth" | "apikey" | "cookie">;
  hasOAuth?: boolean;
  oauth?: {
    clientId?: string;
    deviceCodeUrl?: string;
    tokenUrl?: string;
    refreshUrl?: string;
    /** Non-standard OAuth (e.g. xiaomi-mimo ECDH encrypted-callback flow). */
    custom?: boolean;
    authorizeUrl?: string;
    /** Callback query param carrying the payload instead of ?code=. */
    callbackParam?: string;
    /** Stable key-name label sent as `kn` on the authorize URL. */
    kn?: string;
  };
  authHint?: string;
  /** True when the provider is part of the free-tier set (see FREE_TIER_PROVIDER_IDS). */
  freeTier?: boolean;
  /**
   * Structured free-tier limitations shown on the provider page. Populated for
   * free-tier providers so users can see rate limits, caps, and caveats before
   * configuring a connection. Data sourced from awesome-freellm-apis / freellmapi.
   */
  freeTierInfo?: FreeTierInfo;
  searchConfig?: SearchConfig;
  fetchConfig?: FetchConfig;
  imageConfig?: ImageConfig;
  videoConfig?: VideoConfig;
}

// Free-tier provider limitations shown on the provider page. Data is sourced
// from awesome-freellm-apis (github.com/open-free-llm-api) and freellmapi.co,
// refreshed 2026-08-27. Rate limits are kept free-form because units differ
// across providers (RPM / RPD / TPD / tokens-per-month).
export interface FreeTierInfo {
  /** How the free access works, e.g. "Permanent free tier" or "Renewable credits". */
  accessModel: string;
  /** What signup requires to obtain a key. */
  creditCard: "none" | "registration" | "phone" | "required";
  /** Free-form rate limit summary (e.g. "30 RPM, 14,400 RPD"). */
  rateLimit?: string;
  /** Max context window of free models (e.g. "1M tokens"). */
  maxContext?: string;
  /** Number of models available on the free tier (if known). */
  freeModels?: number;
  /** Whether production use is allowed under the free-tier ToS. */
  productionAllowed?: boolean;
  /** Caveats / quirks worth surfacing (eval-only ToS, session limits, etc.). */
  caveats?: string[];
  /** ISO date the data was last verified. */
  lastVerified?: string;
  /** Source URL for the data. */
  source?: string;
}

export type ServiceKind = "llm" | "tts" | "stt" | "embedding" | "image" | "imageToText" | "webSearch" | "webFetch" | "video" | "music" | "systemone";

interface TTSConfig {
  baseUrl: string;
  authType: "none" | "apikey";
  authHeader: string;
  format: string;
  models: TTSModel[];
}

interface TTSModel {
  id: string;
  name: string;
}

type STTFormat =
  | "openai"
  | "deepgram"
  | "assemblyai"
  | "nvidia-asr"
  | "huggingface-asr"
  | "gemini-stt"
  | "elevenlabs-stt";

interface STTConfig {
  baseUrl: string;
  authType: "none" | "apikey";
  authHeader: "bearer" | "token" | "x-api-key" | "xi-api-key" | "key" | "none";
  format: STTFormat;
  models: STTModel[];
  /** True for providers that require an async upload+poll flow (AssemblyAI). */
  async?: boolean;
}

interface STTModel {
  id: string;
  name: string;
}

interface EmbeddingConfig {
  baseUrl: string;
  authType: "apikey";
  authHeader: string;
  models: EmbeddingModel[];
}

interface EmbeddingModel {
  id: string;
  name: string;
  dimensions: number;
}

export interface ThinkingConfig {
  options: string[];
  defaultMode: string;
  defaultBudgetTokens?: number;
}

interface SearchViaChatConfig {
  defaultModel: string;
  pricingUrl: string;
  freeTier?: string;
}

interface SearchConfig {
  baseUrl: string;
  method: "GET" | "POST";
  authType: "apikey" | "none";
  authHeader: string;
  costPerQuery: number;
  freeMonthlyQuota: number;
  searchTypes: string[];
  defaultMaxResults: number;
  maxMaxResults: number;
  timeoutMs: number;
  cacheTTLMs: number;
}

interface FetchConfig {
  baseUrl: string;
  method: "GET" | "POST";
  authType: "apikey" | "none";
  authHeader: string;
  costPerQuery: number;
  freeMonthlyQuota: number;
  formats: string[];
  maxCharacters: number;
  timeoutMs: number;
}

interface ImageConfig {
  baseUrl: string;
  method: "GET" | "POST";
  authType: "apikey";
  authHeader: string;
  extraHeaders?: Record<string, string>;
}

/** Async video job config (xAI Grok Imagine shape: POST create / GET poll). */
interface VideoConfig {
  baseUrl: string;
}

export interface MediaProviderKind {
  id: ServiceKind;
  label: string;
  icon: string;
  endpoint: {
    method: "GET" | "POST";
    path: string;
  };
}

// Model types
export interface Model {
  id: string;
  name: string;
  provider?: string;
  context?: number;
  pricing?: ModelPricing;
}

interface ModelPricing {
  input?: number;
  output?: number;
  unit?: string;
}

// Combo routing types — mirrors backend `core::combo::ComboStrategy`.
type ComboStrategyName =
  | "fallback"
  | "round-robin"
  | "smart"
  | "fusion"
  | "cheapest"
  | "fastest"
  | "quality";

/** Mirrors backend `ComboStrategyConfig` (camelCase over the wire). */
export interface ComboStrategyConfig {
  fallbackStrategy?: ComboStrategyName | string;
  judgeModel?: string;
  fusionTuning?: Record<string, unknown>;
  /** Smart Router knobs — 9router `comboStrategies[name].routerModel` /
   * `smartPolicy` / `sessionSticky` / `confidenceThreshold`. Only read
   * when `fallbackStrategy` is `"smart"`. */
  routerModel?: string;
  smartPolicy?: string;
  sessionSticky?: boolean;
  confidenceThreshold?: number;
  [key: string]: unknown;
}

export interface ComboStrategyOption {
  value: ComboStrategyName;
  label: string;
}

// Store types

// API types

// Component prop types
export interface ButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  /**
   * Visual style. Claude editorial system uses scarce coral CTAs +
   * cream-canvas secondaries; `primary-on-dark` / `secondary-on-dark`
   * are reserved for content sitting on dark navy product surfaces.
   */
  variant?:
    | "primary"
    | "secondary"
    | "outline"
    | "ghost"
    | "danger"
    | "success"
    | "primary-on-dark"
    | "secondary-on-dark";
  size?: "sm" | "md" | "lg";
  icon?: string;
  iconRight?: string;
  disabled?: boolean;
  loading?: boolean;
  fullWidth?: boolean;
  children?: React.ReactNode;
}

export interface InputProps extends React.InputHTMLAttributes<HTMLInputElement> {
  label?: string;
  error?: string;
  hint?: string;
  icon?: string;
  iconRight?: string;
  inputClassName?: string;
}

export interface ModalProps {
  isOpen: boolean;
  onClose: () => void;
  title?: string;
  children?: React.ReactNode;
  size?: "sm" | "md" | "lg" | "xl";
}

// Utility types
export type ClassNameValue = string | number | boolean | undefined | null | ClassNameValue[];
