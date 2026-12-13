---
name: openproxy-rtk
description: Enable and tune RTK token compression in a local OpenProxy gateway (compress tool-call results to cut input tokens), plus related caveman/ponytail/headroom token-saver settings, via /api/settings and /api/compression/stats. Use to reduce token usage/cost through OpenProxy.
---

# OpenProxy — RTK token compression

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

RTK compresses tool-call results in chat requests before they reach
the upstream model, reducing input tokens (the dashboard describes
roughly 20–40% on tool-heavy traffic), latency, and cost. It is a
server-side setting: clients keep calling
`POST /v1/chat/completions` exactly as before (see
https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-chat/SKILL.md).

Admin `/api/*` endpoints are for the local dashboard: call them from
the same machine / an authenticated dashboard session, or use the
dashboard at `http://localhost:4623/dashboard/token-saver`.

## Enable / disable

RTK is on unless explicitly disabled (`rtkEnabled` setting):

```bash
# read current settings
curl http://localhost:4623/api/settings

# toggle RTK
curl -X PATCH http://localhost:4623/api/settings \
  -H "Content-Type: application/json" -d '{"rtkEnabled": true}'
curl -X PATCH http://localhost:4623/api/settings \
  -H "Content-Type: application/json" -d '{"rtkEnabled": false}'
```

## Measure

```bash
curl "http://localhost:4623/api/compression/stats"
```

Compare stats before/after enabling on representative tool-heavy
traffic; savings depend heavily on how verbose the tool results are.

## Related token-saver settings

Same settings endpoint / dashboard page:

- `cavemanEnabled` / `cavemanLevel` — terse-output style injection.
- `ponytailEnabled` / `ponytailLevel` — minimal-code style injection.
- Headroom proxy integration, managed via `GET /api/headroom/status`
  and the token-saver page.

Change one knob at a time and re-check output quality: compression
that drops details the model needed can cost more in retries than it
saves in tokens. If answers degrade on tool-heavy tasks, disable RTK
and compare.
