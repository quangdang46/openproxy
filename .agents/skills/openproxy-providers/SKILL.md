---
name: openproxy-providers
description: Configure AI providers in a local OpenProxy gateway: OAuth subscriptions, API-key providers, free tiers, and OpenAI/Anthropic-compatible custom endpoints, via the dashboard or the /api/providers admin API. Use to connect, test, or manage provider connections in OpenProxy.
---

# OpenProxy — Providers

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

Admin `/api/*` endpoints below are for the local dashboard: call them
from the same machine / an authenticated dashboard session. They are
not inference endpoints and do not take the `/v1` API key as their
credential. When in doubt, use the dashboard at
`http://localhost:4623/dashboard/providers` — it covers every flow
below, including interactive OAuth.

## Connection types

- **OAuth** — subscription sign-in (e.g. Claude Code, Codex, Copilot,
  Cursor). Interactive: start from the dashboard, or via
  `GET /api/oauth/<provider>/authorize` and the related
  `GET /api/oauth/<provider>/poll-status`,
  `POST /api/oauth/<provider>/exchange`, and
  `GET /api/oauth/<provider>/device-code` endpoints. Some
  providers also support credential auto-import from locally
  installed tools.
- **API key** — paste a provider key (OpenAI, Anthropic, Gemini, and
  many more).
- **Free tiers** — e.g. Kiro AI / Vertex AI class providers.
- **Compatible endpoints** — any OpenAI-compatible or
  Anthropic-compatible base URL as a custom provider node.

## Admin API

```bash
# list connections
curl http://localhost:4623/api/providers

# add an API-key connection
curl -X POST http://localhost:4623/api/providers \
  -H "Content-Type: application/json" \
  -d '{"provider": "<provider-id>", "apiKey": "<provider key>"}'

# validate credentials before saving
curl -X POST http://localhost:4623/api/providers/validate \
  -H "Content-Type: application/json" \
  -d '{"provider": "<provider-id>", "apiKey": "<provider key>"}'

# test an existing connection / list its models
curl -X POST http://localhost:4623/api/providers/<connection-id>/test
curl http://localhost:4623/api/providers/<connection-id>/models

# update / delete a connection
curl -X PUT http://localhost:4623/api/providers/<connection-id> \
  -H "Content-Type: application/json" -d '{...}'
curl -X DELETE http://localhost:4623/api/providers/<connection-id>
```

An unknown provider id returns `400 Invalid provider`; a missing key
for a key-based provider is likewise rejected. Never echo a user's
provider key back into chat, logs, or files.

## Verify

After connecting, confirm the provider's models are routable:

```bash
curl http://localhost:4623/v1/models -H "Authorization: Bearer $OPENPROXY_KEY"
```

Models appear as `provider/model`. Then build a fallback chain over
them: https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-combos/SKILL.md
