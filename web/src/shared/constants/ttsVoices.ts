/**
 * Per-model TTS voice resolution — port of 9router
 * `open-sse/config/ttsModels.js` (`TTS_MODELS_CONFIG.voices` +
 * `getTtsVoicesForModel`, lines ~200-228).
 *
 * Flat voice catalogs are served by the backend `/api/catalog` pseudo-aliases
 * (`<provider>-tts-voices`, e.g. `openai-tts-voices`); this module only
 * encodes the per-model deltas the flat catalog cannot express:
 *
 * - openai/openrouter: `tts-1` / `tts-1-hd` accept only the 9 standard voices
 *   (gpt-4o-mini-tts accepts all 13 — the flat list already covers it).
 * - ollama-local: non-English Phonon checkpoints only accept `default`.
 * - xiaomi-mimo: preset voices are language-independent and have no flat
 *   catalog alias upstream, so they are embedded verbatim from ttsModels.js.
 */

export interface TtsVoiceEntry {
  id: string;
  name?: string;
  gender?: string;
}

// ttsModels.js VOICES_STANDARD — the 9 voices shared by tts-1 / tts-1-hd.
const STANDARD_VOICE_IDS = [
  "alloy",
  "ash",
  "coral",
  "echo",
  "fable",
  "nova",
  "onyx",
  "sage",
  "shimmer",
];

const STANDARD_VOICE_MODELS: Record<string, string[]> = {
  openai: ["tts-1", "tts-1-hd"],
  openrouter: ["openai/tts-1", "openai/tts-1-hd"],
};

// ttsModels.js PHONON_DEFAULT_VOICE models — language-specific checkpoints
// reject preset voices (the adapter falls back to `default` on a 400).
const OLLAMA_DEFAULT_ONLY_MODELS = new Set([
  "phonon:multilingual",
  "phonon:40m-multilingual",
  "phonon:de",
  "phonon:40m-de",
  "phonon:es",
  "phonon:40m-es",
  "phonon:fr",
  "phonon:40m-fr",
  "phonon:pt",
  "phonon:40m-pt",
]);

// ttsModels.js MIMO_VOICES — Xiaomi MiMo preset voices. `mimo_default` maps
// to 冰糖 on the CN cluster, Mia elsewhere (upstream comment).
const MIMO_VOICES: TtsVoiceEntry[] = [
  { id: "mimo_default", name: "mimo_default" },
  { id: "冰糖", name: "冰糖" },
  { id: "茉莉", name: "茉莉" },
  { id: "苏打", name: "苏打" },
  { id: "白桦", name: "白桦" },
  { id: "Mia", name: "Mia" },
  { id: "Chloe", name: "Chloe" },
  { id: "Milo", name: "Milo" },
  { id: "Dean", name: "Dean" },
];

/**
 * Voices accepted by `modelId` for `providerId`. `flatVoices` is the
 * provider's flat catalog voice list (`<voiceKey>` or `<providerId>-tts-voices`
 * pseudo-alias). Returns the effective list — never null — mirroring
 * `getTtsVoicesForModel` falling back to `allVoices`.
 */
export function getTtsVoicesForModel(
  providerId: string,
  modelId: string,
  flatVoices: TtsVoiceEntry[],
): TtsVoiceEntry[] {
  if (providerId === "xiaomi-mimo") return MIMO_VOICES;
  if (providerId === "ollama-local" && OLLAMA_DEFAULT_ONLY_MODELS.has(modelId)) {
    const fallback = flatVoices.find((v) => v.id === "default");
    return [fallback ?? { id: "default", name: "Default" }];
  }
  const standardModels = STANDARD_VOICE_MODELS[providerId];
  if (standardModels?.includes(modelId)) {
    const allowed = new Set(STANDARD_VOICE_IDS);
    return flatVoices.filter((v) => allowed.has(v.id));
  }
  return flatVoices;
}
