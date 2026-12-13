---
name: openproxy-stt
description: Speech-to-text transcription through a local OpenProxy gateway via POST /v1/audio/transcriptions (OpenAI-compatible multipart upload), routed to connected STT providers such as Whisper/Deepgram class services. Use to transcribe audio through OpenProxy.
---

# OpenProxy — Speech-to-text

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

`POST /v1/audio/transcriptions` — OpenAI transcription shape,
`multipart/form-data` upload:

```bash
curl -X POST http://localhost:4623/v1/audio/transcriptions \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -F "file=@audio.mp3" \
  -F "model=<provider/model-or-stt-combo>"
```

Optional form fields, when the provider supports them: `language`,
`response_format`, `temperature`, `prompt`.

## Response

JSON by default:

```json
{"text": "Hello world..."}
```

With a non-JSON `response_format` the body may be plain text — check
`Content-Type` before parsing.

## Notes

- The model id is `provider/model` (or an STT combo name); discover
  configured models via `GET /v1/models`.
- Accepted audio formats and size limits are provider-specific;
  mp3/wav uploads are the safest default.
- Errors return JSON with an `error` field; a model error usually
  means no STT provider is connected yet — setup via
  https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-providers/SKILL.md
