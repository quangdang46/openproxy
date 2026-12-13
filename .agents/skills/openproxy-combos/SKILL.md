---
name: openproxy-combos
description: Build and manage OpenProxy combos: ordered fallback chains across providers/models (chat and media kinds) via the dashboard or the /api/combos admin API, then use the combo name as the model. Use for failover, round-robin, and multi-provider routing in OpenProxy.
---

# OpenProxy — Combos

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

A combo is a named, ordered list of `provider/model` entries.
Calling any `/v1/*` endpoint with `model` set to the combo name makes
OpenProxy try each entry in sequence, failing over on rate limits and
errors. Combos exist per capability kind (chat, image, tts, stt,
embedding, webSearch, webFetch, video, …).

Admin `/api/*` endpoints are for the local dashboard: call them from
the same machine / an authenticated dashboard session, or use the
dashboard at `http://localhost:4623/dashboard/combos`.

## Admin API

```bash
# list combos
curl http://localhost:4623/api/combos

# create (201; duplicate name -> 400 "Combo name already exists")
curl -X POST http://localhost:4623/api/combos \
  -H "Content-Type: application/json" \
  -d '{"name": "my-combo",
       "models": ["<provider/model-a>", "<provider/model-b>"]}'

# media-kind combo: add "kind", e.g. "image", "tts", "webSearch"
curl -X POST http://localhost:4623/api/combos \
  -H "Content-Type: application/json" \
  -d '{"name": "my-search", "kind": "webSearch",
       "models": ["<search-provider-a>", "<search-provider-b>"]}'

# read / update / delete (unknown id -> 404 "Combo not found")
curl http://localhost:4623/api/combos/<id>
curl -X PUT http://localhost:4623/api/combos/<id> \
  -H "Content-Type: application/json" \
  -d '{"models": ["<provider/model-b>", "<provider/model-a>"]}'
curl -X DELETE http://localhost:4623/api/combos/<id>

# health of a combo's members; presets; test a model
curl http://localhost:4623/api/combos/<id>/health
curl http://localhost:4623/api/combos/presets
curl -X POST http://localhost:4623/api/combos/test-model \
  -H "Content-Type: application/json" -d '{"model": "<provider/model>"}'
```

Combo names allow letters, numbers, `-`, `_`, `.` only.

## Use it

Pass the combo name as `model` — no other change:

```bash
curl -X POST http://localhost:4623/v1/chat/completions \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -d '{"model": "my-combo",
       "messages": [{"role": "user", "content": "Hello"}]}'
```

## Strategy

Default is ordered fallback. Round-robin is a per-combo setting
stored in settings (`comboStrategies.<name>.fallbackStrategy` =
`"round-robin"`) via `PATCH /api/settings`; the dashboard combos page
exposes it as a toggle. Order members by preference: strongest /
cheapest first, reliable fallback last. Only include models whose
providers are actually connected (check `GET /v1/models`).
