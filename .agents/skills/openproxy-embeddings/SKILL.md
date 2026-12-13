---
name: openproxy-embeddings
description: Create text embeddings (vectors for RAG / semantic search) through a local OpenProxy gateway via POST /v1/embeddings (OpenAI-compatible), routed to connected embedding providers or a combo. Use when an app needs embeddings through OpenProxy.
---

# OpenProxy — Embeddings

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

`POST /v1/embeddings` — OpenAI Embeddings shape:

```bash
curl -X POST http://localhost:4623/v1/embeddings \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -d '{
    "model": "<provider/model-or-embedding-combo>",
    "input": "Text to embed"
  }'
```

`input` also accepts an array of strings for batch embedding:

```json
{"model": "<provider/model>", "input": ["first", "second"]}
```

## Response

Standard OpenAI shape — one entry per input, in order:

```json
{
  "data": [{"index": 0, "embedding": [0.012, -0.034, "..."]}],
  "usage": {"prompt_tokens": 4, "total_tokens": 4}
}
```

## Notes

- Vector dimensionality is fixed by the chosen model; store the model
  id alongside vectors and never mix models in one index.
- `model` may be an embedding-kind combo name for provider failover,
  but failover across different embedding models changes the vector
  space — prefer a single model for a given index
  (see https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-combos/SKILL.md).
- Batch size limits are provider-specific; chunk large corpora.
