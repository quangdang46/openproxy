//! Provider domain pure cores for OpenProxy (ported from 9Router), merged from
//! `js-values` crate (`js_bridge` -> `js_values`).
//!
//! Each source's authoritative engine is one domain module: `registry*` /
//! `provider_*` / `models_*` (registry + model catalogs), `executors_*`
//! (per-provider executor pure helpers), plus per-provider helpers
//! (auth shaping, model maps, request/response shaping, quota
//! classification). Where the former crate had both a typed API and a
//! scaffold `port` engine, the typed API keeps plain names and the
//! engine is kept under `*_value` names (core precedent). Network
//! fetch, SSE streaming, process/browser IO and clock/random side
//! channels are implemented in-crate (entropy, reqwest transport and
//! SQLite store seams in `handler_seam`). `webtools_engine` is the shared
//! web-tools Value engine (copied from `rust/web-tools` port) used by
//! the chatgpt/deepseek web adapters without an extra crate dep.

#![forbid(unsafe_code)]

pub mod browser_pool; // pooled CDP sessions for web executors
pub mod browser_profile_cache; // browser-profile-cache
pub mod catalog_sync; // catalog-sync
pub mod cdp_page; // round-7 minimal CDP page driver for DOM web executors
pub mod chatgpt_web_adapter; // chatgpt-web-adapter
pub mod chatgpt_web_attachments; // chatgpt-web-attachments
pub mod chatgpt_web_browser_session; // chatgpt-web-browser-session
pub mod chatgpt_web_delta; // chatgpt-web-delta
pub mod chatgpt_web_first_party; // chatgpt-web-first-party
pub mod chatgpt_web_imagegen_http; // chatgpt-web-imagegen-http
pub mod chatgpt_web_sentinel; // chatgpt-web-sentinel
pub mod claude_cli_version; // claude-cli-version
pub mod claude_cloaking; // claude-cloaking
pub mod claude_settings; // claude-settings
pub mod claude_signature; // claude-signature
pub mod codex_profiles; // codex-profiles
pub mod codex_settings; // codex-settings
pub mod codex_tool_schema; // codex-tool-schema
pub mod cursor_agent; // round-7 Cursor AgentService bidi HTTP/2 client
pub mod cursor_auto_import; // cursor-auto-import
pub mod cursor_checksum; // cursor-checksum
pub mod cursor_models; // cursor-models
pub mod cursor_protobuf; // cursor-protobuf
pub mod cursor_resp; // cursor-resp
pub mod deepseek_pow; // deepseek-pow
pub mod deepseek_stream_format; // deepseek-stream-format
pub mod deepseek_tui_settings; // deepseek-tui-settings
pub mod deepseek_web; // deepseek-web
pub mod deepseek_web_tool_binding; // deepseek-web-tool-binding
pub mod deepseekwebtools_rs; // deepseekwebtools-rs
pub mod devin_mcp_bridge; // round-7 devin client-tools MCP bridge
pub mod devin_settings; // devin-settings
pub mod dom_web; // round-7 gemini-web/muse-web DOM chat+media, chatgpt-web image HTTP
pub mod entropy;
pub mod executors_antigravity; // executors-antigravity
pub mod executors_browser_check; // executors-browser-check
pub mod executors_chatgpt_web_tools; // executors-chatgptWebTools
pub mod executors_codex; // executors-codex
pub mod executors_commandcode; // executors-commandcode
pub mod executors_cursor; // executors-cursor
pub mod executors_deepseek_web; // executors-deepseek_web
pub mod executors_deepseek_web_done_terminator; // executors-deepseek-web-done-terminator
pub mod executors_deepseek_web_oracle; // executors-deepseek-web-oracle
pub mod executors_deployment; // modal/predibase/nlpcloud/enally/completions (UI-catalog providers, no oracle executor)
pub mod executors_devin_cli; // executors-devin_cli
pub mod executors_gemini_web; // executors-gemini_web
pub mod executors_grok_cli; // executors-grok_cli
pub mod executors_grok_web; // executors-grok-web
pub mod executors_iflow; // executors-iflow
pub mod executors_index; // executors-index
pub mod executors_kiro; // executors-kiro
pub mod executors_minimax_code; // executors-minimax-code
pub mod executors_opencode; // executors-opencode
pub mod executors_opencode_zen; // executors-opencode_zen
pub mod executors_perplexity_web; // executors-perplexity_web
pub mod executors_qoder; // executors-qoder
pub mod executors_trae; // executors-trae
pub mod executors_uc_web; // executors-uc-web
pub mod executors_windsurf; // executors-windsurf
pub mod executors_zed; // executors-zed
pub mod gemini_web; // gemini-web
pub mod gemini_web_capabilities; // gemini-web-capabilities
pub mod gemini_web_mode_selection; // gemini-web-mode-selection
pub mod grok_cli_bulk_import; // grok-cli-bulk-import
pub mod grok_cli_models; // grok-cli-models
pub mod grok_tls_client; // grok-tls-client
pub mod grok_web_tools; // grok-web-tools
pub mod handler_seam; // store + HTTP transport seams for handler cores // OS entropy (crypto.randomUUID/randomBytes)
pub mod kimchi_models; // kimchi-models
pub mod kimchi_strip; // kimchi-strip
pub mod kiro_api_key; // kiro-api-key
pub mod kiro_external_idp; // kiro-external-idp
pub mod kiro_import_cli_proxy; // kiro-import-cli-proxy
pub mod kiro_oauth_import; // kiro-oauth-import
pub mod kiro_session_replay; // kiro-session-replay
pub mod kiro_to_claude_response; // kiro-to-claude-response
pub mod kiro_to_openai; // kiro-to-openai
pub mod live_models; // live model catalog resolvers (v1/models LIVE_MODEL_RESOLVERS)
pub mod local_device_linux; // round-7 local-device TTS on Linux (espeak-ng)
pub mod mimo_account; // mimo-account
pub mod mimo_login_status; // mimo-login-status
pub mod minimax_code_lease; // minimax-code-lease
pub mod minimax_code_usage; // minimax-code-usage
pub mod minimax_tts_voices; // minimax-tts-voices
pub mod models_catchall; // models-catchall
pub mod models_custom; // models-custom
pub mod models_info; // models-info
pub mod muse_web; // muse-web
pub mod muse_web_prompt; // muse-web-prompt
pub mod opencode_fingerprint; // opencode-fingerprint
pub mod precise_chat; // round-6 precise-501 chat transports (zed/trae/windsurf/perplexity/grok/uc)
pub mod precise_ide; // round-6 precise-501 IDE transports (cursor/qoder/devin-cli)
pub mod precise_media; // round-6 precise-501 media transports (google/edge/local TTS, comfyui, veoaifree)
pub mod precise_web; // round-6 precise-501 web transports (deepseek/chatgpt HTTP, muse session)
pub mod provider_id_models; // provider-id-models
pub mod provider_models; // provider-models
pub mod providers_test_batch; // providers-test-batch
pub mod qoder_attachment_rewrite; // round-7 qoder attachment upload rewrite
pub mod qoder_attachments; // qoder-attachments
pub mod qoder_constants; // qoder-constants
pub mod qoder_context_tier; // qoder-context-tier
pub mod qoder_cosy; // qoder-cosy
pub mod qoder_encoding; // qoder-encoding
pub mod qoder_models; // qoder-models
pub mod qoder_queue; // qoder-queue
pub mod qoder_sse; // qoder-sse
pub mod registry; // provider-registry
pub mod registry_capabilities; // provider-capabilities
pub mod registry_data; // provider-registry-data
pub mod registry_node_detail; // provider-node-detail
pub mod registry_nodes; // provider-nodes
pub mod registry_overrides; // provider-overrides
pub mod registry_utils; // provider-utils
pub mod service_registry; // PROVIDER_MEDIA mirror: media/search/systemone configs
pub mod systemone_core; // systemone-core
pub mod systemone_router; // systemone-router
#[cfg(test)]
pub(crate) mod test_fake_bin; // compiled fake-CLI fixtures (cross-platform)
pub mod webtools_engine;
pub mod zed_auth; // zed-auth // shared web-tools engine (rust/web-tools)
