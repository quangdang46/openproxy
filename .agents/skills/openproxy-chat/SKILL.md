---
name: openproxy-chat
description: Chat and code generation through a local OpenProxy gateway via the OpenAI-compatible POST /v1/chat/completions endpoint (streaming, tools, multimodal), plus /v1/responses and Anthropic-compatible /v1/messages. Use when an app or agent should call LLMs through OpenProxy.
---

# OpenProxy — Chat

## Connection (all OpenProxy skills)

- Base URL: `http://localhost:4623` — the server's default bind is
  `127.0.0.1:4623` (`--host`/`--port` flags, or `HOST`/`PORT` env vars).
  If the user runs it elsewhere, ask for / use their base URL instead.
- Auth: send the OpenProxy API key as `Authorization: Bearer <key>`
  (`x-api-key: <key>` is also accepted). Keys are created in the
  dashboard or via `POST /api/keys` (see the `openproxy` entry skill).
  Inference endpoints enforce the key when the `requireApiKey` setting
  is on (the default): a missing key returns `401 Missing API key`, a
  wrong one `401 Invalid API key`.
- Model names are `provider/model` (e.g. `cc/claude-sonnet-5`) or the
  name of a combo (fallback chain). Discover what is actually
  configured before guessing:

  ```bash
  curl http://localhost:4623/v1/models -H "Authorization: Bearer $OPENPROXY_KEY"
  ```

- If nothing answers, the server is not running or no provider is
  connected yet — follow the entry skill
  (https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy/SKILL.md) instead of retrying blindly.
  A model with no connected provider behind it will error; that is a
  setup problem, not a request-format problem.

## Endpoint

`POST /v1/chat/completions` — OpenAI Chat Completions shape.
OpenProxy translates to the upstream provider's native format, so the
same request works across providers and combos.

```bash
curl -X POST http://localhost:4623/v1/chat/completions \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -d '{
    "model": "<provider/model-or-combo>",
    "messages": [
      {"role": "system", "content": "You are concise."},
      {"role": "user", "content": "Explain combos in one sentence."}
    ],
    "temperature": 0.7,
    "max_tokens": 1000
  }'
```

Response is the standard OpenAI object: read
`choices[0].message.content`; `usage` carries token counts.
Note: reasoning-heavy models can return empty content with
`finish_reason: "length"` if `max_tokens` is too small — raise it.

## Streaming

Add `"stream": true`; the response is Server-Sent Events
(`data: {...}` chunks ending in `data: [DONE]`), standard OpenAI
chunk shape (`choices[0].delta.content`).

## Tools / multimodal

- Tool calling: pass OpenAI-style `tools` and `tool_choice`; tool
  calls come back in `choices[0].message.tool_calls`.
- Images: use OpenAI-style content parts
  (`{"type": "image_url", "image_url": {"url": "..."}}`) with a
  vision-capable model/combo.

Support depends on the upstream model behind the chosen
`provider/model` or combo member.

## Other chat surfaces on the same server

- `POST /v1/responses` — OpenAI Responses API shape.
- `POST /v1/messages` — Anthropic Messages shape (this is what
  Claude Code-style clients use; point their base URL at
  `http://localhost:4623/v1`).

Pick the surface matching your client library; model naming and auth
are identical.

## Tips

- Prefer a combo name as `model` for automatic failover across
  providers (see https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-combos/SKILL.md).
- `401` = missing/invalid OpenProxy key. `403 ... not allowed to use
  model ...` = per-key model restrictions. Provider/model errors
  usually mean that provider is not connected — check
  `GET /v1/models`.
