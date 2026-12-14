# PRECISE501 — round-6 precise-501 providers: verdicts, blockers, wiring

> Historical record (2026-12-12, round 6; later rounds wired several
> items below — see `docs/feature-matrix.md` and
> `docs/feature-test-matrix.md` for current status). Test counts and
> worker/coordinator references below are as recorded then.

Worker J, 2026-12-12. Scope: provider-side transports in
`crates/providers/**` only. Server wiring (`crates/server/src/lib.rs`
`PRECISE_CHAT_PROVIDERS` / `media_gate()`) is the coordinator's; exact
snippets are at the bottom. **Nothing here was verified against a live
account** — no credentials were available; every transport is proven
against loopback mocks only (`cargo test -p openproxy-providers
precise_` → 34 passed; full package 181 passed; clippy
`--all-targets -- -D warnings` clean; fmt clean).

## Audit answer: were implementations already there unwired?

Mostly no. The existing `executors_*.rs` modules are pure shaping
ports (Value-typed builders/parsers) with no transports, except
deepseek's cached token exchange. They were reused as building blocks
(zed NDJSON unwrap, trae query flatten, windsurf request builder +
gRPC-web framing, perplexity/grok/uc shaping, cursor protobuf +
checksum, qoder COSY + encoding, devin prompt shaping, grok TLS
client, chatgpt sentinel hash, deepseek PoW solver). The transports
below are new: `src/precise_media.rs`, `src/precise_chat.rs`,
`src/precise_ide.rs`, `src/precise_web.rs`.

## Verdict table

Chat (14 precise): **12 transport-complete**, 2 browser-bound
(gemini-web, muse-web chat). uc-web chat is media-only in the oracle
(its chat `execute` returns 400) — media transport complete.

| Provider | Verdict | Entry point |
|---|---|---|
| chatgpt-web | ✅ HTTP turn (Turnstile → browser fallback, round 8; precise 501 only with no browser/cookie) | `precise_web::chatgpt_web_chat` + `chatgpt_fetch_access_token`; fallback `dom_web::chatgpt_web_chat_browser_request` |
| deepseek-web | ✅ userToken → PoW SSE | `precise_web::deepseek_web_chat` |
| gemini-web | ⛔ browser-bound (see below) | cookie helpers only |
| grok-web | ✅ chat + image/video via TLS client | `precise_chat::grok_web_chat`, `grok_web_media` |
| muse-web | ⛔ chat/video DOM-bound; session renewal ✅ | `precise_web::muse_renew_session` |
| perplexity-web | ✅ cookie/Bearer SSE | `precise_chat::perplexity_chat` |
| uc-web | ✅ media (chat is 400 in oracle) | `precise_chat::uc_web_media` |
| cursor | ✅ legacy Connect; AgentService bidi ⛔ | `precise_ide::cursor_chat` |
| windsurf | ✅ unary gRPC-web | `precise_chat::windsurf_chat` |
| devin-cli | ✅ ACP stdio (client-tools bridge ⛔) | `precise_ide::devin_acp_chat` (sync) |
| qoder / qoder-cn | ✅ COSY SSE (PAT exchange server-side) | `precise_ide::qoder_chat` |
| trae | ✅ JWT session + SSE events | `precise_chat::trae_chat` |
| zed | ✅ token exchange + NDJSON | `precise_chat::zed_completions`, `zed_models` |

Media:

| Provider | Verdict | Entry point |
|---|---|---|
| google-tts | ✅ batchexecute + chunking | `precise_media::google_tts_synthesize` |
| edge-tts | ✅ Bing HTTP (oracle is **not** WS) | `precise_media::edge_tts_synthesize`, `edge_tts_voices` |
| local-device | ✅ macOS/Windows; Linux precise error | `precise_media::local_device_synthesize` (sync), `local_device_voices` |
| comfyui images | ✅ real ComfyUI protocol (oracle is a stub) | `precise_media::comfyui_generate` |
| grok-web video/image | ✅ | `precise_chat::grok_web_media` |
| uc-web image/video | ✅ | `precise_chat::uc_web_media` |
| veoaifree-web image/video | ✅ WP AJAX, no auth | `precise_media::veo_free_generate` |
| muse-web video | ⛔ DOM automation | — |
| chatgpt-web / gemini-web images | ⛔ browser path in oracle | — |

All chat transports return a buffered `precise_chat::ChatOutcome`
(`content`, `reasoning`, ordered `deltas`/`reasoning_deltas` for SSE
re-emission, `finish_reason`, token counts, `tool_calls`,
`session_id`, `fingerprint`). Errors are
`precise_media::TransportError { status, message }` — map `status`
straight to the HTTP response. Every async entry point takes a
`base_url_override` seam (`providerSpecificData.baseUrl`) for
loopback mocks; pass `None` in production unless the connection
overrides it.

## Remaining blockers (evidence)

- **gemini-web chat/images** — Playwright DOM automation +
  StreamGenerate response capture only; no plain-HTTP protocol in the
  oracle. `js/9router/open-sse/executors/gemini-web.js`,
  `executors/gemini-web/domCapture.js`. Needs the browser pool.
  `precise_web::normalize_cookie_header(raw, Some("__Secure-1PSID"))`
  covers credential normalization.
- **muse-web chat/video** — Playwright DOM automation against
  muse.ai (Hatch). `executors/muse-web.js`,
  `executors/muse-web/dom.js`. Only `/api/session` renewal + VM wake
  are plain HTTP (`executors/muse-web/session.js`) — implemented as
  `muse_renew_session`; persist the returned `cookie_header`.
- **chatgpt-web Turnstile** — superseded by the round-8 addendum
  below (browser fallback implemented, fixture-proven).
- **cursor AgentService** (`agent.v1.AgentService/Run`) — HTTP/2
  bidirectional stream with mid-stream exec/KV replies; reqwest here
  lacks http2/stream features. Run-frame builder exists
  (`precise_ide::cursor_build_agent_run_frame`); transport does not.
  Legacy `StreamUnifiedChatWithTools` Connect path is complete.
- **devin-cli client-tools MCP bridge** — oracle bridge is a Node
  script; not ported. `DevinOptions.mcp_servers` is passthrough only.
- **qoder PAT exchange + live model_config + attachment upload
  rewrite** — left to server resolvers. `qoder_chat` takes resolved
  `QoderCredentials` and optional `model_config`; static fallback
  covers only smodel/cmodel, other models without a live config are
  the oracle's hard error.
- **local-device on Linux** — oracle has macOS `say` / Windows SAPI
  only; no espeak path was invented. Returns
  `precise_media::LOCAL_DEVICE_UNSUPPORTED`.
- **Live verification** — impossible without real credentials for
  every provider above; mocks prove wire shape, not upstream
  acceptance (Cloudflare, sentinel scoring, COSY, Clerk rotation).

## Divergences from oracle (deliberate)

- google-tts: oracle has no chunking; implemented 200-char
  sentence/space chunking (short text = oracle-identical single
  request), MP3 frames concatenated.
- edge-tts: SSML text is XML-escaped (oracle interpolates raw);
  voice gender heuristic kept at oracle parity
  (`voiceId.toLowerCase().includes("male")`, misses e.g. GuyNeural).
- local-device Windows: real SAPI→WAV; oracle
  `synthesizeMacOrWin` spawns `say` on Windows too (cannot work).
- comfyui: oracle `imageProviders/comfyui.js` is a placeholder stub
  (base `http://localhost:8188`, models flux-dev/sdxl). Implemented
  the real protocol `/prompt` → `/history/{id}` → `/view` with a
  default txt2img workflow; checkpoint naming is the operator's
  (`ComfyUiOptions.checkpoint` / full `workflow` override with
  `{{prompt}}` substitution).
- grok-web chat: no tool-manifest bridging; deepseek/chatgpt tool
  turns take a server-prepared `prompt_override` (webTools contract
  stays server-side).
- veoaifree artifact download: https + public-host SSRF guard,
  ftyp sniff, 100 MB cap.

## Server wiring snippets (coordinator, `crates/server/src/lib.rs`)

Remove from `PRECISE_CHAT_PROVIDERS`: chatgpt-web, cursor,
deepseek-web, devin-cli, grok-web, perplexity-web, qoder, qoder-cn,
trae, uc-web, windsurf, zed. Keep gemini-web and muse-web with
updated blockers (Playwright DOM; cite this file). In `media_gate()`:
Speech edge-tts/google-tts/local-device → `Wired`; Images comfyui,
grok-web, uc-web, veoaifree-web → `Wired`; keep chatgpt-web,
gemini-web, muse-web images `Precise`.

Dispatch sketch (credential = stored connection fields, `psd` =
providerSpecificData; `base = psd.baseUrl`):

```rust
use openproxy_providers::{precise_chat as pc, precise_ide as pi,
    precise_media as pm, precise_web as pw};
// ChatOutcome → completion JSON / SSE from deltas; TransportError
// {status, message} → error response with that status.

"deepseek-web" => pw::deepseek_web_chat(&cred.api_key, model,
    &body["messages"], &body, tool_prompt.as_deref(),
    psd_history_window, base).await,
"chatgpt-web" => {
    let cookie = pw::normalize_cookie_header(&cred.api_key, None);
    let token = pw::chatgpt_fetch_access_token(&cookie, base).await?;
    pw::chatgpt_web_chat(&token, &cookie, messages,
        tool_prompt.as_deref(),
        &pw::ChatGptOptions { base_url: base.map(String::from),
            ..Default::default() }).await
}
"grok-web" => pc::grok_web_chat(&cred.api_key, model,
    &body["messages"], base).await,
"perplexity-web" => pc::perplexity_chat(access_token, session_token,
    model, &body["messages"], body.get("tools"), thinking,
    follow_up_uuid, base).await, // persist outcome.session_id as
                                  // next follow_up_uuid (backend_uuid)
"trae" => pc::trae_chat(&jwt, model, &body["messages"], &psd, base).await,
"windsurf" => pc::windsurf_chat(&cred.api_key, model,
    &body["messages"], base).await,
"cursor" => pi::cursor_chat(&access_token, machine_id, ghost_mode,
    model, messages, tools, reasoning_effort, base).await,
"qoder" | "qoder-cn" => pi::qoder_chat(&pi::QoderCredentials {
        user_id, access_token, name, email, machine_id,
        region: (provider == "qoder-cn").then(|| "cn".into()) },
    model, &body, model_config.as_ref(), base,
    max_queue_replays, queue_delay).await,
"devin-cli" => tokio::task::spawn_blocking(move ||
    pi::devin_acp_chat(&model, &messages,
        &pi::DevinOptions::default())).await?,
"zed" => pc::zed_completions(&pc::ZedCredentials { user_id,
        access_token, organization_id, system_id },
    model, provider_wire_name /* anthropic|open_ai|google|x_ai */,
    provider_request /* server translator output */, thread_id,
    prompt_id, base).await, // Vec<Value> raw events → translator
```

Media sketch:

```rust
// Speech → (base64, "mp3")
"google-tts" => pm::google_tts_synthesize(text, Some(model), base).await,
"edge-tts" => pm::edge_tts_synthesize(text, voice, base).await,
"local-device" => tokio::task::spawn_blocking(move ||
    pm::local_device_synthesize(&text, voice.as_deref())).await?,
// Images/video → Vec<MediaArtifact> (Url | Base64{b64,mime}),
// comfyui → Vec<(base64, mime)>
"comfyui" => pm::comfyui_generate(prompt, Some(model), size, n,
    &pm::ComfyUiOptions { base_url: base.map(String::from),
        ..Default::default() }).await,
"grok-web" => pc::grok_web_media(&cred.api_key, kind, prompt, size,
    duration, n, base, None).await,
"uc-web" => { let (artifacts, rotated) = pc::uc_web_media(
        &cred.api_key, kind, prompt, Some(model), size, duration,
        resolution, input_image, &pc::UcOptions::default()).await?;
    if let Some(cookie) = rotated { persist_credential(cookie) }
    artifacts }
"veoaifree-web" => pm::veo_free_generate(prompt, kind, size,
    &pm::VeoOptions::default()).await,
```

Notes for wiring: persist UC rotated cookie and muse renewed cookie
back to the connection; perplexity session cache is server-side;
zed `provider_request` translation reuses existing server
translators; qoder PAT→credentials and live `model_config` fetch are
server resolvers; devin/local-device are sync → `spawn_blocking`.

## Files changed (worker J only)

- New: `src/precise_media.rs`, `src/precise_chat.rs`,
  `src/precise_ide.rs`, `src/precise_web.rs`, `PRECISE501.md`.
- `src/lib.rs`: 4 module registrations.
- `Cargo.toml`: `flate2 = "1"` (already in Cargo.lock transitively;
  lockfile gains one dependency edge), `tokio` rt+time promoted from
  dev-dependencies. No WebSocket crate needed — edge-tts oracle is
  HTTP.

## Round-7 addendum (worker A): DOM executors implemented

Supersedes the gemini-web / muse-web / chatgpt-web-image rows
above. New: `src/dom_web.rs`, `src/cdp_page.rs` (+ 2 lib.rs
registrations). Server wiring notes:
`~/workspace/openproxy-work/A7-wiring.txt` (coordinator).

| Provider | Verdict | Entry point |
|---|---|---|
| gemini-web chat | ✅ DOM over pooled CDP (cookie session + browser binary required at runtime; 503 oracle message when no browser) | `dom_web::gemini_web_chat` (sync) + `gemini_web_precheck` |
| gemini-web images | ✅ DOM image capture | `dom_web::gemini_web_image` (sync) |
| muse-web chat | ✅ session renewal + DOM over pooled CDP | `dom_web::muse_web_chat` (async, returns rotated cookie) + `muse_web_precheck` |
| muse-web image/video | ✅ DOM attachment/link capture | `dom_web::muse_web_media` (async, returns rotated cookie) |
| chatgpt-web images | ✅ plain-HTTP picture_v2 (oracle primary path; Turnstile → browser fallback, round 8) | `dom_web::chatgpt_web_image` (async); fallback `dom_web::chatgpt_web_image_browser` |

Proven against local fixture pages mimicking the oracle DOM
(selectors, thinking overlay, mode indicator, approval card,
attachment presentations, quota batchexecute hook) in a real
headless Chromium via the browser pool, plus loopback HTTP mocks
for muse session renewal and chatgpt picture_v2. Not verified
against live accounts; gemini mode-selection selectors are
unvalidated in the oracle itself and fail closed (400) when the
indicator does not confirm. Chat dispatch enumeration is
129/129 wired (128 chat + uc-web media-only; asserted in
`crates/server/tests/round6_dispatch.rs`); gemini/muse additionally need a browser
binary and a real logged-in cookie session at runtime.

## Round-7 addendum (worker B): cursor bidi + devin MCP + qoder attachments + local-device Linux

Supersedes the cursor/devin/qoder/local-device ⛔ rows above.
New: `src/cursor_agent.rs`, `src/devin_mcp_bridge.rs`,
`src/qoder_attachment_rewrite.rs`, `src/local_device_linux.rs`
(+ lib.rs registrations; precise_ide/precise_media hooks).
Server wiring notes: `~/workspace/openproxy-work/B7-wiring.txt`
(coordinator) — cursor dispatch swap, devin body swap + MCP
subcommand in main.rs, local-device voices route.

| Provider | Verdict | Entry point |
|---|---|---|
| cursor AgentService | ✅ bidi HTTP/2 (exec/KV mid-stream replies, MCP tool_call, empty-turn tail retry, strict-proxy fail-closed) | `cursor_agent::cursor_chat_dispatch` / `cursor_agent_chat` |
| devin-cli client tools | ✅ MCP bridge (native Rust stdio server via host subcommand, seeded results, ACP title/rawInput → tool_calls) | `precise_ide::devin_acp_chat_with_body` + `devin_mcp_bridge::run_client_tools_mcp_from_env` |
| qoder attachments | ✅ upload rewrite inside qoder_chat (COSY multipart PUT, sha256 cache, stubs, 6MiB budget) | `qoder_attachment_rewrite::rewrite_qoder_message_attachments` |
| local-device Linux | ✅ espeak-ng/espeak when installed (oracle has no Linux backend; precise 501 otherwise) | `local_device_linux::{linux_voices,linux_synthesize_with_bin}` via precise_media |

Proven against local mocks only: scripted h2 AgentService
(request_context + KV acks required before text), fake devin ACP
subprocess verifying MCP config/seeding/permission mode, loopback
HTTP upload mock, fake espeak-ng + real ffmpeg. Not verified
against live Cursor/Devin/Qoder accounts (no credentials here).

## Round-8 addendum (worker B): ChatGPT Turnstile browser fallback

Oracle evidence first, because it contradicts the obvious design:
`executors/chatgpt-web/sentinel.js` `fetchSentinelHeaders` never
throws its `TurnstileRequiredError` (a Turnstile demand is
"informational"; only requirements + proof tokens are returned),
and the token is never extracted for an HTTP retry.
`chatgpt-web.js` `#executeHttp` returns null only on
`code === "TURNSTILE_REQUIRED"` or /Turnstile/i, and `execute`
then runs the clean-room browser turn (`adapter.js` pooled
context + storage state → `browserSession.js` →
`firstParty.js`): discover ChatGPT's own first-party module by
semantic markers, inject a blob bridge, then in-page
`finalizeRequirements(false, "none")` →
`Promise.all([proofManager.getEnforcementToken(requirements,
{forceSync: true}), turnstileManager.getEnforcementToken(
requirements)])` → `buildSentinelHeaders(requirements,
turnstile, proof, null, null, null)` (or the newer
`resolveIntegrity(prepare)` webpack path), and
`requestClient.safePost("/f/conversation", {additionalHeaders,
skipJsonTransform: true})` in-page. Images are the exception:
`imageGen.js` `sentinelHeaders(page)` + `pageAccessToken(page)`
do return headers/token to the host.

Implemented to that shape:

| Path | Verdict | Entry point |
|---|---|---|
| chatgpt-web chat, Turnstile demanded | ✅ HTTP first; on the precise Turnstile 501 the dispatcher retries the in-page first-party turn on a pooled browser lease (cookie session required); no browser/cookie keeps the precise 501 naming the requirement — no token is ever fabricated | `dom_web::chatgpt_web_chat_browser_request` (sync, blocking thread) via `precise_dispatch` |
| chatgpt-web images, Turnstile demanded | ✅ sentinel headers + access token minted in-page (oracle `imageGen.js` shape), then the existing picture_v2 HTTP flow presents exactly those headers (divergence: oracle fetches prepare/conversation in-page; endpoints/headers identical) | `dom_web::chatgpt_web_image_browser` |
| contract discovery | ✅ full + partial contract (incl. `resolveIntegrity` webpack module) accumulated across assets, `./name.js` reference following, blob-bridge injection with CSP/pageerror capture | `chatgpt_web_first_party::{parse_partial_module_contract, build_bridge_module_source}` + `dom_web` discovery |

Proven against loopback fixtures only: mock sentinel demanding
Turnstile → precise 501 with no conversation attempt
(`precise_web` test); real headless Chromium + fixture page +
fixture first-party asset (turnstile manager mints a fixture
token in-page) + mock `/backend-api` asserting
`OpenAI-Sentinel-Turnstile-Token` / proof / requirements headers
reach `/f/conversation`, the direct-conversation SSE parses to
the reply, and the image flow presents the in-page headers +
page access token to picture_v2 (`dom_web` fixture tests, skip
when no browser binary). **Not verified against live
chatgpt.com** — real Turnstile enforcement, current bundle
contract markers, CSP on blob-module injection, and account
session behaviour remain live-only unknowns.

Remaining precise limits on this path: attachment-bearing
browser turns are a precise 501 (oracle in-page file
registration/upload not ported; the HTTP path likewise does not
carry attachments), and unsupported clean-room models are the
oracle adapter's 400.
