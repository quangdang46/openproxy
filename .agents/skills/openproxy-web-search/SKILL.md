---
name: openproxy-web-search
description: Web search through a local OpenProxy gateway via POST /v1/search, routed to connected search providers or a web-search combo. Use when an agent needs current web results through OpenProxy.
---

# OpenProxy — Web search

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

`POST /v1/search`. Required fields: `query`, and `model` (or
`provider`) naming a connected search provider or a web-search combo.

```bash
curl -X POST http://localhost:4623/v1/search \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -d '{
    "model": "<search-provider-or-combo>",
    "query": "What is the latest news about AI?",
    "search_type": "web",
    "max_results": 5
  }'
```

## Response

JSON with a `results` array; each result carries fields such as
`title`, `url`, and a text snippet (exact fields vary by provider):

```json
{"results": [{"title": "...", "url": "https://...", "text": "..."}]}
```

Cite result URLs when you use facts from them.

## Notes

- Missing `query` or `model`/`provider` returns `400` naming the
  missing field.
- A provider that does not support web search, or has no connected
  credentials, errors explicitly — pick a search provider/combo the
  user actually connected (setup:
  https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-providers/SKILL.md). With a combo, OpenProxy
  advances to the next member on errors and on empty results.
- Extra options (`search_type`, `max_results`, domain filters, …)
  are provider-specific; the example above is the safe common set.
