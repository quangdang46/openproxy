//! `GET /v1/models/{kind}`, `GET /v1/models/{provider}/{model}` and
//! `GET /v1/models/info?id=...` — oracle
//! `js/9router/src/app/api/v1/models/[...model]/route.js` and
//! `.../models/info/route.js`.
//!
//! The catch-all route (route.js:40-78): a single segment matching
//! `KIND_SLUG_MAP` (image, tts, stt, embedding, image-to-text, web)
//! returns the kind-filtered list; anything else is a single-model
//! lookup against the same LLM catalog as `GET /v1/models`, with
//! per-key filtering applied first (`filterModelsListForKey`), so a
//! restricted key gets the exact 404
//! `{"error":{"message":"The model '<id>' does not exist or you do
//! not have access to it.","type":"invalid_request_error",
//! "code":"model_not_found"}}` for models outside its allow list.
//! `/v1/models/info` has NO key filtering in the oracle
//! (info/route.js never reads the key) and none here.
//!
//! Kind-list / info data sources vs the oracle's
//! `buildModelsList(kindFilter)` (v1/models/route.js:330-665) and
//! `lookup` (info/route.js:47-77): the Rust catalog snapshot
//! (`ai-models.json`) carries only `{alias: [{id, name}]}`, so the
//! per-model registry fields (`kind`, `params`, `capabilities`,
//! `dimensions`) are embedded below as `REGISTRY_MODEL_FIELDS`,
//! extracted 2026-12-12 from the oracle registry
//! (`js/9router/open-sse/providers/registry/*.js`, the source of
//! `PROVIDER_MODELS`): every non-LLM entry (384: embedding 131,
//! image 121, tts 47, video 44, stt 27, systemone 14). LLM entries
//! carry no info fields in the oracle registry (no `params` /
//! `options` / `dimensions` / `contextWindow` on any llm model), so
//! nothing is missing for them. `searchConfig` for info comes from
//! `openproxy_providers::service_registry` (12 of 13 oracle
//! searchConfig providers; glm, a transport provider absent there,
//! is supplemented inline from registry/glm.js:77-88).
//! Remaining divergences, mirroring the existing `/v1/models` one
//! (static catalog always included, not only connected providers):
//! - kind lists include static-catalog models for unconnected
//!   providers, and `web` entries for every provider whose
//!   `serviceKinds` includes the kind;
//! - duplicate ids across kinds (gemini-2.5-pro llm + stt): info
//!   follows oracle `list.find` (first entry wins, `?kind=`
//!   disambiguates); the LLM list keeps the llm entry instead of
//!   replicating the oracle `staticModelKindById` Map last-wins
//!   drop (route.js:483-485).

use std::collections::{HashMap, HashSet};

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Value};

use crate::{key_access, models_routes, AppState};

/// Per-model registry fields for non-LLM models, extracted from the
/// oracle registry (see module docs). Shape:
/// `{alias: [[id, kind, params?, capabilities?, dimensions?], ...]}`
/// in registry order; a `!` suffix on `kind` marks a duplicate id
/// whose first occurrence is an earlier (llm) entry
/// (gemini-2.5-pro/flash/flash-lite stt duplicates).
const REGISTRY_MODEL_FIELDS: &str = r#"{"assemblyai":[["universal-3-pro","stt",["language"]],["universal-2","stt",["language"]],["best","stt"],["nano","stt"]],"black-forest-labs":[["flux-pro-1.1","image",["n","size"]],["flux-pro-1.1-ultra","image",["size"]],["flux-pro","image",["n","size"]],["flux-dev","image",["n","size"]],["flux-kontext-pro","image",["size"],["edit"]],["flux-kontext-max","image",["size"],["edit"]]],"chatgpt-web":[["gpt-image-2","image",["n","size"]]],"cloudflare-ai":[["@cf/cloudflare/clef-flash","systemone"],["@cf/black-forest-labs/flux-2-klein-9b","image",["size"]],["@cf/black-forest-labs/flux-2-klein-4b","image",["size"]],["@cf/black-forest-labs/flux-2-dev","image",["size"]],["@cf/leonardo/lucid-origin","image",["size"]],["@cf/leonardo/phoenix-1.0","image",["size"]],["@cf/black-forest-labs/flux-1-schnell","image",["size"]],["@cf/bytedance/stable-diffusion-xl-lightning","image",["size"]],["@cf/lykon/dreamshaper-8-lcm","image",["size"]],["@cf/runwayml/stable-diffusion-v1-5-img2img","image",["size"],["edit"]],["@cf/runwayml/stable-diffusion-v1-5-inpainting","image",["size"],["edit","mask"]],["@cf/stabilityai/stable-diffusion-xl-base-1.0","image",["size"]]],"comfyui":[["flux-dev","image",["n","size"]],["sdxl","image",["n","size"]]],"deepgram":[["nova-3","stt",["language"]],["nova-2","stt",["language"]],["whisper-large","stt",["language"]],["nova","stt"]],"el":[["scribe_v1","stt",["language","response_format","timestamps_granularity","tag_audio_events","diarize","num_speakers"]],["scribe_v2","stt",["language","response_format","timestamps_granularity","tag_audio_events","diarize","num_speakers"]]],"fal-ai":[["fal-ai/flux/schnell","image",["n","size"]],["fal-ai/flux/dev","image",["n","size"]],["fal-ai/flux-pro/v1.1","image",["n","size"]],["fal-ai/flux-pro/v1.1-ultra","image",["n","size"]],["fal-ai/recraft-v3","image",["n","size","style"]],["fal-ai/ideogram/v2","image",["n","size","style"]],["fal-ai/stable-diffusion-v35-large","image",["n","size"]]],"fireworks":[["nomic-ai/nomic-embed-text-v1.5","embedding"]],"gemini-web":[["gemini-image","image",["n","size"]]],"gh":[["text-embedding-3-small","embedding"],["text-embedding-ada-002","embedding"]],"grok-web":[["grok-image","image",["n","size"]],["grok-video","video",["seconds","size"]]],"groq":[["whisper-large-v3","stt",["language","response_format","temperature","prompt"]],["whisper-large-v3-turbo","stt",["language","response_format","temperature","prompt"]],["distil-whisper-large-v3-en","stt",["language","response_format","temperature","prompt"]]],"huggingface":[["black-forest-labs/FLUX.1-schnell","image",[]],["black-forest-labs/FLUX.1-dev","image",[]],["black-forest-labs/FLUX.1-Krea-dev","image",[]],["black-forest-labs/FLUX.1-Kontext-dev","image",[],["edit"]],["black-forest-labs/FLUX.2-dev","image",[],["edit"]],["black-forest-labs/FLUX.2-klein-9B","image",[],["edit"]],["black-forest-labs/FLUX.2-klein-4B","image",[],["edit"]],["black-forest-labs/FLUX.2-klein-base-9B","image",[],["edit"]],["black-forest-labs/FLUX.2-klein-base-4B","image",[],["edit"]],["stabilityai/stable-diffusion-xl-base-1.0","image",[]],["stabilityai/stable-diffusion-3.5-large","image",[]],["stabilityai/stable-diffusion-3.5-large-turbo","image",[]],["Qwen/Qwen-Image","image",[]],["Qwen/Qwen-Image-2512","image",[]],["Qwen/Qwen-Image-Edit","image",[],["edit"]],["Qwen/Qwen-Image-Edit-2509","image",[],["edit"]],["Qwen/Qwen-Image-Edit-2511","image",[],["edit"]],["ideogram-ai/ideogram-4-fp8","image",[]],["tencent/HunyuanImage-3.0","image",[]],["Tongyi-MAI/Z-Image-Turbo","image",[]],["krea/Krea-2-Turbo","image",[]],["HiDream-ai/HiDream-I1-Fast","image",[]],["playgroundai/playground-v2.5-1024px-aesthetic","image",[]],["openai/whisper-large-v3","stt",[]],["openai/whisper-large-v3-turbo","stt",[]]],"mistral":[["mistral-embed","embedding"]],"muse-web":[["muse-image","image",["n","size"]],["muse-video","video",["size","seconds","image"]]],"nace":[["drex-max","systemone"],["drex-v2.0","systemone"]],"nanobanana":[["nanobanana-flash","image",["n","size"]],["nanobanana-pro","image",["n","size"]]],"nebius":[["Qwen/Qwen3-Embedding-8B","embedding"]],"nvidia":[["nvidia/nv-embedqa-e5-v5","embedding"],["nvidia/parakeet-ctc-1.1b-asr","stt",["language"]],["fastpitch","tts"],["tacotron2","tts"]],"ollama-local":[["clef","systemone"],["clef-flash","systemone"],["phonon:latest","tts",["voice","response_format"]],["phonon","tts",["voice","response_format"]],["phonon:multilingual","tts",["voice","response_format"]],["phonon:40m-multilingual","tts",["voice","response_format"]],["phonon:en","tts",["voice","response_format"]],["phonon:31m-en","tts",["voice","response_format"]],["phonon:40m-en","tts",["voice","response_format"]],["phonon:de","tts",["voice","response_format"]],["phonon:40m-de","tts",["voice","response_format"]],["phonon:es","tts",["voice","response_format"]],["phonon:40m-es","tts",["voice","response_format"]],["phonon:fr","tts",["voice","response_format"]],["phonon:40m-fr","tts",["voice","response_format"]],["phonon:pt","tts",["voice","response_format"]],["phonon:40m-pt","tts",["voice","response_format"]],["nomic-embed-text","embedding",null,null,768],["nomic-embed-text:latest","embedding",null,null,768],["nomic-embed-text:v1.5","embedding",null,null,768],["nomic-embed-text:137m-v1.5-fp16","embedding",null,null,768],["nomic-embed-text-v2-moe","embedding",null,null,768],["nomic-embed-text-v2-moe:latest","embedding",null,null,768],["qwen3-embedding","embedding",null,null,4096],["qwen3-embedding:latest","embedding",null,null,4096],["qwen3-embedding:8b","embedding",null,null,4096],["qwen3-embedding:8b-q4_K_M","embedding",null,null,4096],["qwen3-embedding:8b-q8_0","embedding",null,null,4096],["qwen3-embedding:8b-fp16","embedding",null,null,4096],["qwen3-embedding:4b","embedding",null,null,2560],["qwen3-embedding:4b-q4_K_M","embedding",null,null,2560],["qwen3-embedding:4b-q8_0","embedding",null,null,2560],["qwen3-embedding:4b-fp16","embedding",null,null,2560],["qwen3-embedding:0.6b","embedding",null,null,1024],["qwen3-embedding:0.6b-q8_0","embedding",null,null,1024],["qwen3-embedding:0.6b-fp16","embedding",null,null,1024],["bge-m3","embedding",null,null,1024],["bge-m3:latest","embedding",null,null,1024],["bge-m3:567m","embedding",null,null,1024],["bge-m3:567m-fp16","embedding",null,null,1024],["bge-large","embedding",null,null,1024],["bge-large:latest","embedding",null,null,1024],["bge-large:335m","embedding",null,null,1024],["bge-large:335m-en-v1.5-fp16","embedding",null,null,1024],["mxbai-embed-large","embedding",null,null,1024],["mxbai-embed-large:latest","embedding",null,null,1024],["mxbai-embed-large:335m","embedding",null,null,1024],["mxbai-embed-large:v1","embedding",null,null,1024],["mxbai-embed-large:335m-v1-fp16","embedding",null,null,1024],["embeddinggemma","embedding",null,null,768],["embeddinggemma:latest","embedding",null,null,768],["embeddinggemma:300m","embedding",null,null,768],["embeddinggemma:300m-bf16","embedding",null,null,768],["embeddinggemma:300m-qat-q4_0","embedding",null,null,768],["embeddinggemma:300m-qat-q8_0","embedding",null,null,768],["embeddinggemma-2","embedding",null,null,768],["embeddinggemma-2:latest","embedding",null,null,768],["embeddinggemma-2:740m","embedding",null,null,768],["embeddinggemma-2:740m-bf16","embedding",null,null,768],["embeddinggemma-2:740m-q8_0","embedding",null,null,768],["embeddinggemma-2:570m","embedding",null,null,768],["embeddinggemma-2:570m-bf16-text-audio","embedding",null,null,768],["embeddinggemma-2:570m-q8_0-text-audio","embedding",null,null,768],["embeddinggemma-2:440m","embedding",null,null,768],["embeddinggemma-2:440m-bf16-text-vision","embedding",null,null,768],["embeddinggemma-2:440m-q8_0-text-vision","embedding",null,null,768],["embeddinggemma-2:270m","embedding",null,null,768],["embeddinggemma-2:270m-bf16-text","embedding",null,null,768],["embeddinggemma-2:270m-q8_0-text","embedding",null,null,768],["all-minilm","embedding",null,null,384],["all-minilm:latest","embedding",null,null,384],["all-minilm:33m","embedding",null,null,384],["all-minilm:22m","embedding",null,null,384],["all-minilm:l12-v2","embedding",null,null,384],["all-minilm:l6-v2","embedding",null,null,384],["all-minilm:33m-l12-v2-fp16","embedding",null,null,384],["all-minilm:22m-l6-v2-fp16","embedding",null,null,384],["snowflake-arctic-embed","embedding",null,null,1024],["snowflake-arctic-embed:latest","embedding",null,null,1024],["snowflake-arctic-embed:335m","embedding",null,null,1024],["snowflake-arctic-embed:137m","embedding",null,null,768],["snowflake-arctic-embed:110m","embedding",null,null,768],["snowflake-arctic-embed:33m","embedding",null,null,384],["snowflake-arctic-embed:22m","embedding",null,null,384],["snowflake-arctic-embed:l","embedding",null,null,1024],["snowflake-arctic-embed:m","embedding",null,null,768],["snowflake-arctic-embed:m-long","embedding",null,null,768],["snowflake-arctic-embed:s","embedding",null,null,384],["snowflake-arctic-embed:xs","embedding",null,null,384],["snowflake-arctic-embed:335m-l-fp16","embedding",null,null,1024],["snowflake-arctic-embed:137m-m-long-fp16","embedding",null,null,768],["snowflake-arctic-embed:110m-m-fp16","embedding",null,null,768],["snowflake-arctic-embed:33m-s-fp16","embedding",null,null,384],["snowflake-arctic-embed:22m-xs-fp16","embedding",null,null,384],["snowflake-arctic-embed2","embedding",null,null,1024],["snowflake-arctic-embed2:latest","embedding",null,null,1024],["snowflake-arctic-embed2:568m","embedding",null,null,1024],["snowflake-arctic-embed2:568m-l-fp16","embedding",null,null,1024],["granite-embedding","embedding",null,null,384],["granite-embedding:latest","embedding",null,null,384],["granite-embedding:278m","embedding",null,null,768],["granite-embedding:30m","embedding",null,null,384],["granite-embedding:30m-en","embedding",null,null,384],["granite-embedding:278m-fp16","embedding",null,null,768],["granite-embedding:30m-en-fp16","embedding",null,null,384],["paraphrase-multilingual","embedding",null,null,768],["paraphrase-multilingual:latest","embedding",null,null,768],["paraphrase-multilingual:278m","embedding",null,null,768],["paraphrase-multilingual:278m-mpnet-base-v2-fp16","embedding",null,null,768],["laya","embedding",null,null,1024],["laya:latest","embedding",null,null,1024],["laya:421m-english-bf16","embedding",null,null,1024],["laya:322m-multilingual-bf16","embedding",null,null,1024],["laya:421m-typed-decisions-bf16","embedding",null,null,1024]],"ollama":[["clef","systemone"],["clef-flash","systemone"],["clef:cloud","systemone"]],"openai":[["text-embedding-3-large","embedding"],["text-embedding-3-small","embedding"],["text-embedding-ada-002","embedding"],["tts-1","tts"],["tts-1-hd","tts"],["gpt-4o-mini-tts","tts"],["whisper-1","stt",["language","response_format","temperature","prompt"]],["gpt-4o-transcribe","stt",["language","response_format","temperature","prompt"]],["gpt-4o-mini-transcribe","stt",["language","response_format","temperature","prompt"]],["gpt-image-2.5","image",["n","size","quality","response_format"]],["gpt-image-2.5-flare","image",["n","size","quality","response_format"]],["gpt-image-2.5-sunburst","image",["n","size","quality","response_format"]],["gpt-image-1","image",["n","size","quality","response_format"]],["dall-e-3","image",["size","quality","style","response_format"]],["dall-e-2","image",["n","size","response_format"]]],"ocz":[["jev-1.13","systemone"],["jev-1.13-free","systemone"]],"oc":[["jev-1.13-free","systemone"]],"openrouter":[["openai/text-embedding-3-large","embedding"],["openai/text-embedding-3-small","embedding"],["openai/text-embedding-ada-002","embedding"],["qwen/qwen3-embedding-8b","embedding"],["perplexity/pplx-embed-v1-4b","embedding"],["perplexity/pplx-embed-v1-0.6b","embedding"],["nvidia/llama-nemotron-embed-vl-1b-v2:free","embedding"],["openai/gpt-4o-mini-tts","tts"],["openai/tts-1-hd","tts"],["openai/tts-1","tts"],["openai/dall-e-3","image",["size","quality","style","response_format"]],["openai/gpt-image-1","image",["n","size","quality","response_format"]],["google/imagen-3.0-generate-002","image",["n","size"]],["black-forest-labs/FLUX.1-schnell","image",["n","size"]],["google/veo-3.1","video",["duration","aspect_ratio","resolution"]],["openai/sora-2-pro","video",["duration","aspect_ratio","resolution"]],["bytedance/seedance-2.0","video",["duration","aspect_ratio","resolution"]],["typesafe/jev-1.13","systemone"]],"recraft":[["recraftv3","image",["n","size","style"]],["recraftv2","image",["n","size","style"]]],"runwayml":[["gen4_image","image",["size"]],["gen4_image_turbo","image",["size"]],["gen4_turbo","video",[]],["gen3a_turbo","video",[]]],"sdwebui":[["stable-diffusion-v1-5","image",["n","size"]],["sdxl-base-1.0","image",["n","size"]]],"selfhosted-embedding":[["embedding","embedding"]],"selfhosted-stt":[["whisper-1","stt",["language","response_format","temperature","prompt"]]],"selfhosted-tts":[["kokoro","tts",["voice","response_format","speed"]]],"sensenova-intl":[["sensenova-u1.5-lite","image",["n","size","output_format","response_format","watermark","prompt_extend"],["text2img","edit"]],["sensenova-u1-fast","image",["n","size","output_format","response_format","watermark","prompt_extend"],["text2img"]]],"sensenova":[["sensenova-u1.5-lite","image",["n","size","output_format","response_format","watermark","prompt_extend"],["text2img","edit"]],["sensenova-u1.5-fast","image",["n","size","output_format","response_format","watermark","prompt_extend"],["text2img"]]],"stability-ai":[["stable-image-ultra","image",["size"]],["stable-image-core","image",["size","style"]],["sd3.5-large","image",["size"]],["sd3.5-large-turbo","image",["size"]],["sd3.5-medium","image",["size"]]],"together":[["BAAI/bge-large-en-v1.5","embedding"],["togethercomputer/m2-bert-80M-8k-retrieval","embedding"]],"uc":[["seedream-v4.5","image",["n","size"]],["seedream-v5","image",["n","size"]],["seedream-v5-flash","image",["n","size","resolution"]],["nano-banana-pro-ultra","image",["n","size","resolution"]],["nano-banana-pro","image",["n","size","resolution"]],["nano-banana","image",["n","size"]],["nano-banana-2","image",["n","size","resolution"]],["gpt-image","image",["n","size","quality"]],["gpt-image-2","image",["n","size"]],["gpt-image-2.5-flare","image",["n","size"]],["gpt-image-2.5-sunburst","image",["n","size"]],["wan-2.6-image","image",["n","size"]],["wan-2.7-text-to-image","image",["n","size"]],["wan-2.7-text-to-image-pro","image",["n","size"]],["prefect-pony-xl","image",["n","size"]],["1.0","image",["n","size"]],["1.1","image",["n","size"]],["2.0","image",["n","size"]],["flux-2-max","image",["n","size"]],["SDXL","image",["n","size"]],["realism","image",["n","size"]],["realism-2","image",["n","size"]],["z-image-turbo","image",["n","size"]],["default","video",["seconds","size","resolution","image"]],["turbo","video",["seconds","size","image"]],["wan-2.2-uncensored","video",["seconds","size","image"]],["wan-2.2-uncensored-v2","video",["seconds","size","image"]],["wan-2.6","video",["seconds","size","image"]],["wan-2.6-ultra","video",["seconds","size","image"]],["wan-2.7","video",["seconds","size","image"]],["wan-2.7-pro","video",["seconds","size","image"]],["wan-2.7-uncensored","video",["seconds","size","image"]],["wan-2.7-uncensored-v2","video",["seconds","size","image"]],["wan-3.0","video",["seconds","size","image"]],["wan-3.0-uncensored","video",["seconds","size","image"]],["wan-3.0-uncensored-pro","video",["seconds","size","image"]],["sora-2","video",["seconds","size","image"]],["sora-2-pro","video",["seconds","size","image"]],["grok-imagine-video","video",["seconds","size","image"]],["bytedance-seedance-2.0","video",["seconds","size","image"]],["seedance-2.0-fast","video",["seconds","size","image"]],["seedance-2.0-uncensored","video",["seconds","size","image"]],["seedance-2.0-fast-uncensored","video",["seconds","size","image"]],["seedance-2.0-mini-uncensored","video",["seconds","size","image"]],["seedance-2.0-mini-turbo","video",["seconds","size","image"]],["seedance-v1.5-pro-uncensored","video",["seconds","size","image"]],["seedance-2.5-uncensored","video",["seconds","size","image"]],["seedance-2.5","video",["seconds","size","image"]],["vidu-q3-uncensored","video",["seconds","size","image"]],["av-gen-v2","video",["seconds","size","image"]],["cosmos-predict","video",["seconds","size","image"]],["minimax-h3","video",["seconds","size","image"]],["happyhorse-1.0","video",["seconds","size","image"]]],"v1m":[["rev-latest","systemone"],["v1m-decision-engine","systemone"]],"venice":[["text-embedding-3-large","embedding"],["text-embedding-bge-m3","embedding"],["text-embedding-qwen3-8b","embedding"],["venice-sd35","image",["n","size"]],["flux-2-pro","image",["n","size"]],["gpt-image-2","image",["n","size","quality"]]],"veo-free":[["veo","video",["seconds","size"]],["seedance","video",["seconds","size"]],["nano-banana","image",["n","size"]]],"vertex":[["veo-3.1-generate-preview","video",["duration","aspect_ratio","resolution","negative_prompt","seed","storage_uri","generate_audio"]],["veo-3.1-fast-generate-preview","video",["duration","aspect_ratio","resolution","negative_prompt","seed","storage_uri","generate_audio"]],["veo-3.0-generate-001","video",["duration","aspect_ratio","resolution","negative_prompt","seed","storage_uri","generate_audio"]],["veo-2.0-generate-001","video",["duration","aspect_ratio","negative_prompt","seed","storage_uri"]]],"voyage-ai":[["voyage-3-large","embedding"],["voyage-3.5","embedding"],["voyage-3.5-lite","embedding"],["voyage-code-3","embedding"],["voyage-finance-2","embedding"],["voyage-law-2","embedding"],["voyage-multilingual-2","embedding"]],"xai":[["grok-2-image-1212","image",["n","response_format"]],["grok-imagine-video","video",["duration","aspect_ratio","resolution"]]],"ag":[["gemini-3.1-flash-image","image",null,["textToImage"]]],"cx":[["gpt-image-2.5","image",["size","quality","background","image_detail","output_format"],["text2img","edit","multiImage"]],["gpt-image-2.5-flare","image",["size","quality","background","image_detail","output_format"],["text2img","edit","multiImage"]],["gpt-image-2.5-sunburst","image",["size","quality","background","image_detail","output_format"],["text2img","edit","multiImage"]],["gpt-image-2.6-flare","image",["size","quality","background","image_detail","output_format"],["text2img","edit","multiImage"]],["gpt-image-2.6-sunburst","image",["size","quality","background","image_detail","output_format"],["text2img","edit","multiImage"]],["gpt-image-2","image",["size","quality","background","image_detail","output_format"],["text2img","edit","multiImage"]],["gpt-image-1.5","image",["size","quality","background","image_detail","output_format"],["text2img","edit","multiImage"]],["gpt-6-sol-image","image",["size","quality","background","image_detail","output_format"],["text2img","edit"]],["transcribe","stt",["response_format"]]],"gemini":[["gemini-embedding-2-preview","embedding"],["gemini-embedding-001","embedding"],["text-embedding-005","embedding"],["text-embedding-004","embedding"],["gemini-3.1-flash-image-preview","image",[]],["gemini-3-pro-image-preview","image",[]],["gemini-2.5-flash-image","image",[]],["gemini-2.5-pro","stt!",["language","prompt"]],["gemini-2.5-flash","stt!",["language","prompt"]],["gemini-2.5-flash-lite","stt!",["language","prompt"]],["gemini-2.0-flash","stt",["language","prompt"]],["gemini-2.5-flash-native-audio-preview-09-17","stt",["language","prompt","system_instruction","setup_timeout_ms","turn_timeout_ms"]],["gemini-3.1-flash-tts-preview","tts"],["gemini-2.5-flash-preview-tts","tts"],["gemini-2.5-pro-preview-tts","tts"],["embedding-001","embedding",null,null,768]],"minimax-cn":[["speech-2.8-hd","tts"],["speech-2.8-turbo","tts"],["speech-2.6-hd","tts"],["speech-2.6-turbo","tts"],["speech-02-hd","tts"],["speech-02-turbo","tts"],["speech-01-hd","tts"],["speech-01-turbo","tts"]],"minimax":[["minimax-image-01","image",["n","size","response_format"]],["speech-2.8-hd","tts"],["speech-2.8-turbo","tts"],["speech-2.6-hd","tts"],["speech-2.6-turbo","tts"],["speech-02-hd","tts"],["speech-02-turbo","tts"],["speech-01-hd","tts"],["speech-01-turbo","tts"]],"xiaomi-mimo":[["mimo-v2.5-tts","tts"]],"xiaomi-tokenplan":[["mimo-v2.5-asr","stt",["language"]],["mimo-v2.5-tts","tts"],["mimo-v2.5-tts-voiceclone","tts"],["mimo-v2.5-tts-voicedesign","tts"]]}"#;

fn registry_model_fields() -> &'static Value {
    static TABLE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| serde_json::from_str(REGISTRY_MODEL_FIELDS).unwrap_or(Value::Null))
}

/// Registry entries for one alias (also tries the provider id's
/// alias, since catalog rows are keyed by alias).
fn registry_entries(alias: &str) -> Vec<Value> {
    let table = registry_model_fields();
    if let Some(rows) = table.get(alias).and_then(Value::as_array) {
        return rows.clone();
    }
    // alias may be a provider id; find the table key resolving to it.
    if let Some(map) = table.as_object() {
        for (key, rows) in map {
            let resolved = openproxy_core::constants::resolve_provider_id_value(json!(key))
                .ok()
                .and_then(|v| v.as_str().map(str::to_string));
            if resolved.as_deref() == Some(alias) {
                return rows.as_array().cloned().unwrap_or_default();
            }
        }
    }
    Vec::new()
}

/// `(kind, is_first_occurrence)` for a registry entry row.
fn entry_kind(row: &Value) -> (String, bool) {
    let raw = row.get(1).and_then(Value::as_str).unwrap_or("llm");
    match raw.strip_suffix('!') {
        Some(kind) => (kind.to_string(), false),
        None => (raw.to_string(), true),
    }
}

/// Exact registry kind for the LLM list / kind lists: the
/// first-occurrence entry's kind, or `None` when the model is not a
/// non-LLM registry entry (llm, or unknown id — callers then apply
/// the oracle unknown-id heuristic, route.js:203-209).
pub(crate) fn registry_first_kind(alias: &str, model_id: &str) -> Option<String> {
    registry_first_kind_map()
        .get(&(alias.to_string(), model_id.to_string()))
        .cloned()
}

/// Precomputed `(alias, model) -> first-occurrence kind` over the
/// static registry table. The direct lookup this replaces cloned
/// the alias's rows per model and, on an alias miss, scanned every
/// table key resolving it to a provider id — ~385 ms per
/// `/v1/models` build (1413 rows) in release profiling, the single
/// largest measured component. Semantics replicate
/// `registry_entries` + the find above exactly: a direct table key
/// wins outright (no fallback when the model is absent under it);
/// otherwise the first table key (table order) resolving to the
/// queried provider id supplies the rows; duplicate (`!`) rows
/// never supply the kind. The table is embedded and immutable, so
/// the map never invalidates.
fn registry_first_kind_map() -> &'static HashMap<(String, String), String> {
    static MAP: std::sync::OnceLock<HashMap<(String, String), String>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<(String, String), String> = HashMap::new();
        let Some(table) = registry_model_fields().as_object() else {
            return map;
        };
        let insert_rows =
            |map: &mut HashMap<(String, String), String>, alias: &str, rows: &Value| {
                for row in rows.as_array().into_iter().flatten() {
                    let Some(model_id) = row.get(0).and_then(Value::as_str) else {
                        continue;
                    };
                    let (kind, first) = entry_kind(row);
                    if first {
                        map.entry((alias.to_string(), model_id.to_string()))
                            .or_insert(kind);
                    }
                }
            };
        for (alias, rows) in table {
            insert_rows(&mut map, alias, rows);
        }
        // Provider-id queries: first resolving key wins, and only
        // for ids that are not themselves direct table keys.
        let mut claimed: HashSet<String> = HashSet::new();
        for (key, rows) in table {
            let Some(resolved) = openproxy_core::constants::resolve_provider_id_value(json!(key))
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
            else {
                continue;
            };
            if resolved == *key
                || table.contains_key(&resolved)
                || !claimed.insert(resolved.clone())
            {
                continue;
            }
            insert_rows(&mut map, &resolved, rows);
        }
        map
    })
}

/// Registry entry for `model_id` of the requested kind (info
/// `?kind=` disambiguation), or the first-occurrence entry when no
/// kind is requested. Returns `(kind, model_fields)` where
/// `model_fields` carries `params`/`capabilities`/`dimensions`
/// when the registry declares them.
fn registry_info_entry(
    alias: &str,
    model_id: &str,
    requested_kind: Option<&str>,
) -> Option<(String, Value)> {
    let rows = registry_entries(alias);
    let matching: Vec<&Value> = rows
        .iter()
        .filter(|row| row.get(0).and_then(Value::as_str) == Some(model_id))
        .collect();
    let row = match requested_kind {
        Some(kind) => matching
            .iter()
            .find(|row| entry_kind(row).0 == kind)
            .copied()?,
        None => matching.iter().find(|row| entry_kind(row).1).copied()?,
    };
    let (kind, _) = entry_kind(row);
    let mut fields = json!({ "id": model_id });
    if let Some(params) = row.get(2).filter(|v| !v.is_null()) {
        fields["params"] = params.clone();
    }
    if let Some(caps) = row.get(3).filter(|v| !v.is_null()) {
        fields["capabilities"] = caps.clone();
    }
    if let Some(dimensions) = row.get(4).filter(|v| !v.is_null()) {
        fields["dimensions"] = dimensions.clone();
    }
    Some((kind, fields))
}

fn json_with_cors(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut().insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    resp
}

/// OPTIONS for both subroutes (oracle: `GET, OPTIONS`, `*` origin;
/// the catch-all also sends `Access-Control-Allow-Headers: *`).
pub async fn v1_models_subroute_options() -> Response {
    let mut resp = StatusCode::OK.into_response();
    let headers = resp.headers_mut();
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        axum::http::HeaderValue::from_static("*"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
        axum::http::HeaderValue::from_static("GET, OPTIONS"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
        axum::http::HeaderValue::from_static("*"),
    );
    resp
}

/// Per-key filtering shared by the catch-all branches
/// ([...model]/route.js:47-56).
fn filter_for_key<'a>(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    data: &'a [Value],
    combos: &[Value],
    aliases: &Value,
    nodes: &[Value],
) -> std::borrow::Cow<'a, [Value]> {
    match models_routes::restricted_key_allow(
        &state.store,
        headers,
        key_access::query_key_owned(uri).as_deref(),
    ) {
        Some(allow) => std::borrow::Cow::Owned(models_routes::filter_v1_models_for_allow(
            data,
            &allow,
            combos,
            aliases,
            nodes,
            models_routes::claude_oauth_fallback(&state.store),
        )),
        None => std::borrow::Cow::Borrowed(data),
    }
}

/// Kind-filtered list (oracle `buildModelsList(kindFilter)`; see
/// module docs for the data-source limits).
fn build_kind_list(state: &AppState, kind_filter: &[String]) -> Vec<Value> {
    let wants = |kind: &str| kind_filter.iter().any(|k| k == kind);
    let mut data: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |data: &mut Vec<Value>, entry: Value| {
        if let Some(id) = entry.get("id").and_then(Value::as_str) {
            if seen.insert(id.to_string()) {
                data.push(entry);
            }
        }
    };

    // Combos first (route.js:398-423): kind defaults to llm, which
    // no kind slug requests.
    let combos = state.store.get_combos().unwrap_or_default();
    for combo in &combos {
        let Some(name) = combo
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let kind = combo.get("kind").and_then(Value::as_str).unwrap_or("llm");
        if !wants(kind) {
            continue;
        }
        if kind == "webSearch" || kind == "webFetch" {
            push(
                &mut data,
                json!({"id": name, "object": "model", "owned_by": "combo", "kind": kind}),
            );
        } else {
            push(&mut data, models_routes::v1_combo_entry(combo, &combos));
        }
    }

    // Custom models by declared type (route.js:530-549 kind lookup).
    for custom in state.store.get_custom_models().unwrap_or_default() {
        let Some(id) = custom
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let alias = custom
            .get("providerAlias")
            .and_then(Value::as_str)
            .or_else(|| custom.get("provider").and_then(Value::as_str))
            .unwrap_or_default();
        if alias.is_empty() {
            continue;
        }
        let ty = custom.get("type").and_then(Value::as_str).unwrap_or("llm");
        let kind = openproxy_gateway::v1_models::model_type_to_kind(ty).unwrap_or("llm");
        if !wants(kind) {
            continue;
        }
        push(
            &mut data,
            json!({"id": format!("{alias}/{id}"), "object": "model", "owned_by": alias}),
        );
    }

    // Static catalog by exact registry kind (route.js:483-485
    // staticModelKindById; duplicate-id stt entries included, the
    // llm first occurrence stays out of non-llm lists).
    if let Some(map) = registry_model_fields().as_object() {
        for (alias, rows) in map {
            for row in rows.as_array().into_iter().flatten() {
                let Some(model) = row.get(0).and_then(Value::as_str) else {
                    continue;
                };
                let (kind, _) = entry_kind(row);
                if !wants(&kind) {
                    continue;
                }
                push(
                    &mut data,
                    json!({"id": format!("{alias}/{model}"), "object": "model", "owned_by": alias}),
                );
            }
        }
    }

    // Web search/fetch: provider IS the model (route.js:634-649).
    for (kind, suffix) in [("webSearch", "search"), ("webFetch", "fetch")] {
        if !wants(kind) {
            continue;
        }
        let providers = openproxy_core::constants::get_providers_by_kind_value(json!(kind))
            .unwrap_or_else(|_| json!([]));
        if let Some(list) = providers.as_array() {
            for provider in list {
                let alias = provider
                    .get("alias")
                    .and_then(Value::as_str)
                    .or_else(|| provider.get("id").and_then(Value::as_str))
                    .unwrap_or_default();
                if alias.is_empty() {
                    continue;
                }
                push(
                    &mut data,
                    json!({
                        "id": format!("{alias}/{suffix}"),
                        "object": "model",
                        "kind": kind,
                        "owned_by": alias,
                    }),
                );
            }
        }
    }

    data
}

/// `GET /v1/models/{*path}` — kind list or single-model lookup
/// ([...model]/route.js:40-78).
pub async fn v1_models_catchall_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Path(path): Path<String>,
) -> Response {
    let segments: Vec<Value> = path.split('/').map(|s| json!(s)).collect();
    let segments_v = Value::Array(segments);
    let identifier = openproxy_providers::models_catchall::join_identifier(&segments_v);
    let kind_filter = openproxy_providers::models_catchall::kind_filter(&segments_v, &identifier);

    let combos = state.store.get_combos().unwrap_or_default();
    let aliases = state
        .store
        .get_model_aliases()
        .unwrap_or_else(|_| json!({}));
    let nodes = state.store.get_provider_nodes(None).unwrap_or_default();

    if let Some(kind_filter) = kind_filter {
        let data = build_kind_list(&state, &kind_filter);
        let data = filter_for_key(&state, &headers, &uri, &data, &combos, &aliases, &nodes);
        return json_with_cors(
            StatusCode::OK,
            openproxy_providers::models_catchall::models_list_body(&data),
        );
    }

    // Single-model lookup against the LLM catalog, filtered first
    // so restricted keys cannot see disallowed models.
    let (data, combos, aliases, nodes) = crate::build_v1_llm_models(&state, false).await;
    let data = filter_for_key(&state, &headers, &uri, &data, &combos, &aliases, &nodes);
    match data
        .iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(identifier.as_str()))
    {
        Some(entry) => json_with_cors(StatusCode::OK, entry.clone()),
        None => json_with_cors(
            StatusCode::NOT_FOUND,
            openproxy_providers::models_catchall::model_not_found_body(&identifier),
        ),
    }
}

#[derive(serde::Deserialize)]
pub struct ModelsInfoQuery {
    pub id: Option<String>,
    pub kind: Option<String>,
}

/// `providerInfo` for `buildInfo` (info/route.js:18-44): the
/// service-registry record carrying `searchConfig`, supplemented
/// for glm (transport provider, registry/glm.js:77-88) which the
/// service registry does not carry.
fn provider_info(provider_id: &str) -> Option<Value> {
    if let Some(record) = openproxy_providers::service_registry::service_provider(provider_id) {
        return Some(record);
    }
    if provider_id == "glm" {
        return Some(json!({
            "searchConfig": {
                "searchTypes": ["web"],
                "defaultMaxResults": 5,
                "maxMaxResults": 50,
            }
        }));
    }
    None
}

/// `lookup(fullId, requestedKind)` (info/route.js:47-77) over the
/// static catalog + embedded registry fields (module docs).
fn lookup_info(full_id: &str, requested_kind: Option<&str>) -> Option<Value> {
    let (alias, model_id) = full_id.split_once('/')?;
    if alias.is_empty() || model_id.is_empty() {
        return None;
    }
    let provider_id = openproxy_core::constants::resolve_provider_id_value(json!(alias))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| alias.to_string());
    let info = provider_info(&provider_id);

    // PROVIDER_MODELS[alias] || PROVIDER_MODELS[providerId]: catalog
    // rows are keyed by alias; also accept rows whose alias resolves
    // to the same provider id. Registry-only models absent from the
    // snapshot (muse-web) still resolve via the embedded table.
    let rows = openproxy_http_api::catalog::ai_models();
    let row = rows
        .iter()
        .find(|r| {
            r.get("provider").and_then(Value::as_str) == Some(alias)
                && r.get("model").and_then(Value::as_str) == Some(model_id)
        })
        .or_else(|| {
            rows.iter().find(|r| {
                r.get("model").and_then(Value::as_str) == Some(model_id)
                    && r.get("provider").and_then(Value::as_str).is_some_and(|a| {
                        openproxy_core::constants::resolve_provider_id_value(json!(a))
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_string))
                            .as_deref()
                            == Some(provider_id.as_str())
                    })
            })
        });
    let registry = registry_info_entry(alias, model_id, requested_kind)
        .or_else(|| registry_info_entry(&provider_id, model_id, requested_kind));
    if row.is_some() || registry.is_some() {
        // Oracle: requestedKind filters list.find by getModelKind;
        // without it the first entry wins (llm for duplicate ids).
        let (kind, mut model) = match registry {
            Some((kind, fields)) => (kind, fields),
            None => {
                if requested_kind.is_some_and(|k| k != "llm") {
                    return None;
                }
                ("llm".to_string(), json!({ "id": model_id }))
            }
        };
        if let Some(name) = row.and_then(|r| r.get("name")).filter(|n| !n.is_null()) {
            model["name"] = name.clone();
        }
        return Some(openproxy_providers::models_info::build_info(
            alias,
            &provider_id,
            &model,
            &kind,
            info.as_ref(),
        ));
    }

    // Web search/fetch virtual models (info/route.js:63-76): gated
    // on searchConfig/fetchConfig presence where the snapshot has
    // it, else serviceKinds membership.
    for (suffix, kind, label, params) in [
        (
            "search",
            "webSearch",
            "Search",
            json!([
                "query",
                "max_results",
                "country",
                "language",
                "time_range",
                "domain_filter",
                "search_type"
            ]),
        ),
        (
            "fetch",
            "webFetch",
            "Fetch",
            json!(["url", "format", "max_characters"]),
        ),
    ] {
        if model_id != suffix {
            continue;
        }
        if requested_kind.is_some_and(|k| k != kind) {
            return None;
        }
        let config_key = if kind == "webSearch" {
            "searchConfig"
        } else {
            "fetchConfig"
        };
        let has_config = info
            .as_ref()
            .is_some_and(|record| record.get(config_key).is_some());
        let providers = openproxy_core::constants::get_providers_by_kind_value(json!(kind))
            .unwrap_or_else(|_| json!([]));
        let provider = providers.as_array().and_then(|list| {
            list.iter().find(|p| {
                p.get("id").and_then(Value::as_str) == Some(provider_id.as_str())
                    || p.get("alias").and_then(Value::as_str) == Some(alias)
            })
        });
        if !has_config && provider.is_none() {
            return None;
        }
        let name = provider
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(&provider_id);
        let model = json!({
            "id": suffix,
            "name": format!("{name} {label}"),
            "params": params,
        });
        return Some(openproxy_providers::models_info::build_info(
            alias,
            &provider_id,
            &model,
            kind,
            info.as_ref(),
        ));
    }
    None
}

/// `GET /v1/models/info?id={alias}/{modelId}` (info/route.js:86-105).
/// No per-key filtering in the oracle.
pub async fn v1_models_info_get(Query(q): Query<ModelsInfoQuery>) -> Response {
    let Some(id) = q.id.filter(|s| !s.is_empty()) else {
        return json_with_cors(
            StatusCode::BAD_REQUEST,
            json!({"error": {
                "message": "Missing required query param: id (e.g. ?id=openai/dall-e-3)",
                "type": "invalid_request_error",
            }}),
        );
    };
    match lookup_info(&id, q.kind.as_deref()) {
        Some(info) => json_with_cors(StatusCode::OK, info),
        None => json_with_cors(
            StatusCode::NOT_FOUND,
            json!({"error": {
                "message": format!("Model not found: {id}"),
                "type": "not_found",
            }}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The precomputed map must agree with the original
    /// `registry_entries` scan for every alias/provider-id/model
    /// combination in (and around) the static table.
    #[test]
    fn registry_first_kind_map_matches_scan() {
        fn scan(alias: &str, model_id: &str) -> Option<String> {
            registry_entries(alias).iter().find_map(|row| {
                if row.get(0).and_then(Value::as_str) != Some(model_id) {
                    return None;
                }
                let (kind, first) = entry_kind(row);
                first.then_some(kind)
            })
        }
        let table = registry_model_fields().as_object().unwrap();
        let mut aliases: Vec<String> = table.keys().cloned().collect();
        for key in table.keys() {
            if let Some(resolved) = openproxy_core::constants::resolve_provider_id_value(json!(key))
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
            {
                aliases.push(resolved);
            }
        }
        aliases.push("no-such-provider".to_string());
        aliases.push("openai".to_string());
        let mut models: Vec<String> = table
            .values()
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|row| row.get(0).and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        models.push("no-such-model".to_string());
        models.sort();
        models.dedup();
        for alias in &aliases {
            for model in &models {
                assert_eq!(
                    registry_first_kind(alias, model),
                    scan(alias, model),
                    "alias={alias} model={model}"
                );
            }
        }
    }
}
