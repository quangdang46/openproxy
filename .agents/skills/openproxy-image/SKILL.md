---
name: openproxy-image
description: Generate images through a local OpenProxy gateway via POST /v1/images/generations (OpenAI-compatible), routed to connected image providers or an image combo. Use for text-to-image requests through OpenProxy.
---

# OpenProxy — Image generation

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

`POST /v1/images/generations` — OpenAI Images shape, proxied to a
connected image provider (e.g. DALL-E / FLUX / Stable Diffusion class
providers, depending on what the user connected).

```bash
curl -X POST http://localhost:4623/v1/images/generations \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -d '{
    "model": "<provider/model-or-image-combo>",
    "prompt": "A cute cat playing piano",
    "n": 1,
    "size": "1024x1024"
  }'
```

## Response

Standard OpenAI shape: `data[]` entries carry either `url` or
`b64_json`, depending on the provider — handle both:

```json
{"data": [{"url": "https://..."}]}
{"data": [{"b64_json": "<base64 png>"}]}
```

Some providers return the image bytes directly with an `image/*`
content type instead of JSON; check `Content-Type` before parsing.

## Notes

- `model` may be an image-kind combo name for provider failover
  (see https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-combos/SKILL.md).
- Supported `size` values and extra parameters are provider-specific;
  start with `1024x1024` and only add parameters the provider is
  known to accept.
- If the model errors as unknown/unconnected, the user has no image
  provider connected yet — that is setup, via
  https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-providers/SKILL.md
