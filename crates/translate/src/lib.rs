//! listed under "translate" in `docs/migration/crates-domain-map.json`
//! into one idiomatic crate, grouped by format/direction:
//! `openai` (OpenAI → Claude/CommandCode/Cursor/Ollama), `claude`
//! (→OpenAI request/response, Claude format helpers, Claude → Kiro),
//! `gemini` (→OpenAI request/response, Gemini format helpers,
//! OpenAI → Gemini), `kiro` (OpenAI → Kiro), `antigravity`
//! (↔OpenAI), `responses` (OpenAI Responses request/response, compact
//! flagging, stream helpers), `vertex` (OpenAI → Vertex) and `shared`
//! (translator concerns engine + typed API, format detection, and the
//! translator load/save/send/translate/console-logs route cores).
//!
//! shared `js-values` crate (`js_bridge` -> `js_values`). Where the
//! former crates had both a wire engine and a typed wrapper, the engine
//! is kept under a `*_value` name and the typed wrapper keeps the plain
//! name. Cross-crate calls into `translator-concerns` are rewired to
//! `shared::concerns_engine`; session-manager, kiro-session-replay,
//! provider-capabilities, responsesapi, claude-signature and max-tokens
//! stay path dependencies on their micro-crates (their domain homes are
//! `core`/`providers`, not yet built) — see module docs.
//!
//! IO (fs/exec/HTTP/chat pipeline/log buffer) is implemented in the
//! translator route cores (`shared::translator_*`, `responses_compact`)
//! over injected seams (store / executor / builder / pipeline /
//! buffer); where no seam exists the handler errors naming the
//! missing injection instead of inventing runtime behaviour.

#![forbid(unsafe_code)]

pub mod antigravity;
pub mod claude;
pub mod gemini;
pub mod kiro;
pub mod openai;
pub mod responses;
pub mod shared;
pub mod vertex;
