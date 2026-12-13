---
name: openproxy-tts
description: Text-to-speech through a local OpenProxy gateway via POST /v1/audio/speech (OpenAI-compatible), returning audio bytes from a connected TTS provider or combo. Use to synthesize speech through OpenProxy.
---

# OpenProxy — Text-to-speech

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

`POST /v1/audio/speech` — OpenAI TTS shape. The response body is
audio bytes (not JSON), so write it to a file:

```bash
curl -X POST http://localhost:4623/v1/audio/speech \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -d '{
    "model": "<provider/model-or-tts-combo>",
    "input": "Hello, this is a test.",
    "voice": "alloy"
  }' \
  --output speech.mp3
```

## Notes

- Check the response `Content-Type` (`audio/*`) and HTTP status
  before treating the body as audio; errors come back as JSON with
  an `error` field.
- Voice names are provider-specific (`alloy` is the OpenAI-style
  default example). `GET /v1/audio/voices` lists voices for
  providers that expose a voice catalog.
- `model` may be a TTS-kind combo name for provider failover
  (see https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-combos/SKILL.md).
- Long input may need splitting per the upstream provider's limits;
  synthesize in chunks and concatenate if a request is rejected for
  length.
