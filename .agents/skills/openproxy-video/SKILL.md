---
name: openproxy-video
description: Generate videos through a local OpenProxy gateway: submit an async job with POST /v1/videos/generations (also /v1/videos/edits and /v1/videos/extensions), then poll GET /v1/videos/<id> until completed and download the MP4. Use for text-to-video / image-to-video through OpenProxy.
---

# OpenProxy — Video generation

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

## Submit a job

`POST /v1/videos/generations` (text-to-video). Related actions:
`POST /v1/videos/edits` and `POST /v1/videos/extensions`.

```bash
curl -X POST http://localhost:4623/v1/videos/generations \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $OPENPROXY_KEY" \
  -d '{
    "model": "<provider/model>",
    "prompt": "A drone shot over a coastline at dawn"
  }'
```

Extra fields (duration, aspect ratio, input image, …) are
provider-specific and forwarded to the upstream provider; only send
fields that provider is known to accept.

## Poll for completion

The submit response contains a job id (`id` / `request_id`) and a
`status`. Poll until it leaves the pending state:

```bash
curl http://localhost:4623/v1/videos/<id> \
  -H "Authorization: Bearer $OPENPROXY_KEY"
```

- `status: "pending"` → wait and poll again (back off; video jobs
  commonly take minutes).
- `status: "completed"` → `video` / `videos[]` entries carry `url`
  and/or `b64_json` plus `mime_type` (typically `video/mp4`).
  Download/decode that as the result.
- `status: "failed"` → read `error` and report it; do not resubmit in
  a tight loop.

Some providers complete synchronously; in that case the submit
response already contains the finished video and there is nothing to
poll.

## Notes

- URL-encode the job id when polling (ids can be long opaque
  strings).
- If the model errors as unknown/unconnected, no video provider is
  connected yet — setup via
  https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/.agents/skills/openproxy-providers/SKILL.md
