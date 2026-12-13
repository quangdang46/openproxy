---
name: openproxy-web-fetch
description: Fetch a URL as markdown/text/html through a local OpenProxy gateway via POST /v1/web/fetch, routed to connected fetch providers or a web-fetch combo. Use to read web pages through OpenProxy.
---

# OpenProxy — Web fetch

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

`POST /v1/web/fetch`. Required fields: `url`, and `model` (or
`provider`) naming a connected fetch provider or a web-fetch combo.
`format` defaults to `markdown` (`text` / `html` where the provider
supports them); `max_characters` optionally truncates the content.

```bash
curl -X POST http://localhost:4623/v1/web/fetch \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -d '{
    "model": "<fetch-provider-or-combo>",
    "url": "https://example.com",
    "format": "markdown"
  }'
```

## Response

```json
{
  "provider": "...",
  "url": "https://example.com",
  "title": "...",
  "content": {"format": "markdown", "text": "...", "length": 1234},
  "metadata": {"author": null, "published_at": null, "language": null}
}
```

Read the page from `content.text`.

## Notes

- Only public URLs are fetchable: private/loopback targets are
  rejected by an SSRF guard (`400`). Do not try to route around it.
- Missing `url` or `model`/`provider` returns `400` naming the
  missing field; a malformed URL returns `400 Invalid URL format`.
- With a combo, OpenProxy advances to the next member on provider
  errors (see https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-combos/SKILL.md).
