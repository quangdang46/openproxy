/**
 * TTS Provider Configuration
 * Centralized config for TTS provider UI behavior
 * Mirrors 9router `src/shared/constants/ttsProviders.js` (v0.5.75 audit).
 */

interface TtsFormatOption {
  value: string;
  label: string;
}

interface TTSProviderConfig {
  hasLanguageDropdown?: boolean;
  hasLanguageHint?: boolean;
  hasModelSelector?: boolean;
  hasBrowseButton?: boolean;
  hasVoiceIdInput?: boolean;
  hasStyleInput?: boolean;
  /** Language hint options (strings) for `hasLanguageHint` providers. */
  languageOptions?: string[];
  voiceSource: "hardcoded" | "api-language" | "config" | "manual";
  modelKey?: string;
  voiceKey?: string;
  voicesPerModel?: boolean;
  apiEndpoint?: string;
  /** Pre-selected voice id when the picker mounts (e.g. MiniMax narrator). */
  defaultVoiceId?: string;
  /** Default `response_format` for the example card (e.g. ollama-local "wav"). */
  defaultFormat?: string;
  /** Output-format options shown in the example card's format select. */
  formatOptions?: TtsFormatOption[];
}

export const TTS_PROVIDER_CONFIG: Record<string, TTSProviderConfig> = {
  "google-tts": {
    hasLanguageDropdown: false,
    hasModelSelector: false,
    hasBrowseButton: true,
    voiceSource: "hardcoded", // languages built from providerModels at runtime
  },
  "openai": {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: "hardcoded",
    modelKey: "openai-tts-models",
    voiceKey: "openai-tts-voices",
    voicesPerModel: true,
  },
  "openrouter": {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: "hardcoded",
    modelKey: "openrouter-tts-models",
    voiceKey: "openrouter-tts-voices",
    voicesPerModel: true,
  },
  "elevenlabs": {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true, // allow manual voice id entry
    voiceSource: "api-language", // grouped by language from backend
    modelKey: "elevenlabs-tts-models",
    apiEndpoint: "/api/media-providers/tts/elevenlabs/voices",
  },
  "edge-tts": {
    hasLanguageDropdown: false,
    hasModelSelector: false,
    hasBrowseButton: true,
    voiceSource: "api-language", // from API with language picker
  },
  "local-device": {
    hasLanguageDropdown: false,
    hasModelSelector: false,
    hasBrowseButton: true,
    voiceSource: "api-language", // from API with language picker
  },
  "selfhosted-tts": {
    hasModelSelector: true,
    hasVoiceIdInput: true,
    hasBrowseButton: false,
    voiceSource: "manual", // model and voice depend on the connected server
  },
  "ollama-local": {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: "hardcoded",
    modelKey: "ollama-local-tts-models",
    voiceKey: "ollama-local-tts-voices",
    voicesPerModel: true,
    defaultVoiceId: "default",
    defaultFormat: "wav",
    formatOptions: [
      { value: "wav", label: "WAV (Binary)" },
      { value: "pcm", label: "PCM (Raw)" },
    ],
  },
  // ── Config-driven providers (load models from providers.js → ttsConfig.models) ──
  "nvidia": {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: "config",
  },
  "hyperbolic": {
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: "config",
  },
  "deepgram": {
    hasModelSelector: false,
    hasBrowseButton: true,
    voiceSource: "api-language",
    apiEndpoint: "/api/media-providers/tts/deepgram/voices",
  },
  "huggingface": {
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: "config",
  },
  "cartesia": {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: "config",
  },
  "playht": {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: "config",
  },
  "coqui": {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: "config",
  },
  "tortoise": {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: "config",
  },
  "inworld": {
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: "api-language",
    modelKey: "inworld-tts-models",
    apiEndpoint: "/api/media-providers/tts/inworld/voices",
  },
  "qwen": {
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: true,
    voiceSource: "config",
  },
  "minimax": {
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: "api-language",
    apiEndpoint: "/api/media-providers/tts/minimax/voices",
    defaultVoiceId: "English_expressive_narrator",
  },
  "minimax-cn": {
    hasModelSelector: true,
    hasBrowseButton: true,
    hasVoiceIdInput: true,
    voiceSource: "api-language",
    apiEndpoint: "/api/media-providers/tts/minimax/voices?provider=minimax-cn",
    defaultVoiceId: "English_expressive_narrator",
  },
  "gemini": {
    hasLanguageDropdown: false,
    hasLanguageHint: true, // sends body.language to guide TTS pronunciation
    hasModelSelector: true,
    hasBrowseButton: false,
    voiceSource: "hardcoded",
    modelKey: "gemini-tts-models",
    voiceKey: "gemini-tts-voices",
    voicesPerModel: true,
  },
  "xiaomi-mimo": {
    hasLanguageDropdown: false,
    hasModelSelector: true,
    hasBrowseButton: false,
    hasVoiceIdInput: false,
    hasStyleInput: true, // style/voice instructions (role: user)
    hasLanguageHint: true, // language dropdown (Auto-detect default); voices are language-independent
    languageOptions: ["Chinese", "English"],
    voiceSource: "hardcoded",
    modelKey: "xiaomi-mimo-tts-models",
    voicesPerModel: true,
  },
};
