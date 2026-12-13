---
name: openproxy
description: Set up and use OpenProxy, a local OpenAI/Anthropic-compatible AI gateway: start the server, connect providers, create API keys and combos, wire AI coding CLI tools, and pick the right capability skill. Start here for any OpenProxy task.
---

# OpenProxy — entry skill

OpenProxy is a local gateway that exposes many AI providers (OAuth
subscriptions, API-key providers, free tiers) behind one
OpenAI/Anthropic-compatible API, with ordered fallback "combos",
usage tracking, and one-click configuration of AI coding CLI tools.
Source: https://github.com/quangdang46/openproxy

## 1. Run the server

Default bind is `127.0.0.1:4623`; dashboard at
`http://localhost:4623/dashboard`.

```bash
# from a source checkout
cargo run -p openproxy-server -- --port 4623
# or a built binary
openproxy-server [--host H] [--port N] [--web-dist DIR] [--data-dir DIR]
```

`HOST`, `PORT`, and `DATA_DIR` env vars are the equivalents of the
flags; state defaults to `~/.openproxy`. Verify it is up:

```bash
curl http://localhost:4623/health
curl http://localhost:4623/api/version
```

## 2. Connect a provider

A fresh install has no upstream credentials, so inference fails until
at least one provider is connected. Easiest: dashboard →
`/dashboard/providers` → add a provider (OAuth sign-in for e.g.
Claude Code / Codex / Copilot / Cursor, an API key for e.g. OpenAI /
Anthropic / Gemini, or a free tier). Details and the admin API:
https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-providers/SKILL.md

## 3. Create an API key

Dashboard home page, or the admin API (admin `/api/*` endpoints are
for the local dashboard — call them from the same machine / an
authenticated dashboard session, not with an inference key):

```bash
curl -X POST http://localhost:4623/api/keys \
  -H "Content-Type: application/json" -d '{"name": "my-agent"}'
curl http://localhost:4623/api/keys
```

Use the returned key as `Authorization: Bearer <key>` on `/v1/*`
calls (`x-api-key: <key>` also works).

## 4. Discover models, then call

Model ids are `provider/model`; a combo name also works as a model.

```bash
curl http://localhost:4623/v1/models -H "Authorization: Bearer $OPENPROXY_KEY"

curl -X POST http://localhost:4623/v1/chat/completions \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -d '{"model": "<provider/model-or-combo>",
       "messages": [{"role": "user", "content": "Hello"}]}'
```

## 5. Optional but recommended: a combo

A combo is an ordered fallback chain — OpenProxy tries each model in
sequence and fails over on rate limits/errors. Create one and use its
name as the `model` everywhere:
https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-combos/SKILL.md

## Capability skills

Read the one matching the task (each is self-contained):

| Skill | Endpoint / area | URL |
|---|---|---|
| Chat | `POST /v1/chat/completions` (also `/v1/responses`, `/v1/messages`) | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-chat/SKILL.md |
| Image generation | `POST /v1/images/generations` | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-image/SKILL.md |
| Video generation | `POST /v1/videos/generations`, poll `GET /v1/videos/<id>` | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-video/SKILL.md |
| Text-to-speech | `POST /v1/audio/speech` | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-tts/SKILL.md |
| Speech-to-text | `POST /v1/audio/transcriptions` | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-stt/SKILL.md |
| Embeddings | `POST /v1/embeddings` | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-embeddings/SKILL.md |
| Web search | `POST /v1/search` | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-web-search/SKILL.md |
| Web fetch | `POST /v1/web/fetch` | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-web-fetch/SKILL.md |
| Providers | `/api/providers` admin API + OAuth | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-providers/SKILL.md |
| Combos | `/api/combos` admin API | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-combos/SKILL.md |
| CLI tools | `/api/cli-tools/*-settings` | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-cli-tools/SKILL.md |
| RTK token compression | `/api/settings` + `/api/compression/stats` | https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-rtk/SKILL.md |

## Troubleshooting

- Connection refused → server not running (step 1) or wrong port.
- `401 Missing API key` / `401 Invalid API key` → send a valid
  OpenProxy key (step 3); this is not the upstream provider's key.
- Model/provider errors → no connected provider serves that model;
  check `GET /v1/models` and the providers skill.
- `403 ... not allowed to use model ...` → the API key has a
  per-key model allow/deny list; use an allowed model or another key.
