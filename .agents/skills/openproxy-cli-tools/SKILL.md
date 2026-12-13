---
name: openproxy-cli-tools
description: Wire AI coding CLI tools (Claude Code, Codex, Cursor, Cline, Continue, Roo, Kilo, Copilot, OpenClaw, OpenCode, and more) into a local OpenProxy gateway, via the dashboard CLI-tools page or the /api/cli-tools/*-settings admin API. Use to point a coding tool at OpenProxy.
---

# OpenProxy — CLI tools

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

OpenProxy can write each supported tool's own config file so the tool
talks to `http://localhost:4623/v1` with an OpenProxy API key and a
chosen `provider/model` or combo. Supported tools include Claude
Code, Codex, Cursor, Cline, Continue, Roo, Kilo, Copilot, OpenClaw,
OpenCode, Cowork, Crush, Droid, Forge, Hermes, Jcode, Pi, Devin, and
more (the dashboard lists the current set).

## Easiest: dashboard

`http://localhost:4623/dashboard/cli-tools` — pick the tool, choose a
model/combo, apply. The card shows current status and can remove the
OpenProxy configuration again.

## Admin API

Admin `/api/*` endpoints are for the local dashboard: call them from
the same machine / an authenticated dashboard session. These
endpoints read/write config files on the machine running OpenProxy —
confirm with the user before applying or removing a tool's config.

```bash
# status of every tool
curl http://localhost:4623/api/cli-tools/all-statuses

# per-tool settings: GET = current, POST = apply, DELETE = remove
curl http://localhost:4623/api/cli-tools/claude-settings
curl -X POST http://localhost:4623/api/cli-tools/claude-settings \
  -H "Content-Type: application/json" \
  -d '{"model": "<provider/model-or-combo>"}'
curl -X DELETE http://localhost:4623/api/cli-tools/claude-settings
```

The same pattern exists per tool, e.g. `codex-settings`,
`cline-settings`, `copilot-settings`, `cursor` (via its card),
`kilo-settings`, `openclaw-settings`, `opencode-settings`,
`cowork-settings`, `crush-settings`, `droid-settings`,
`forge-settings`, `grok-build-settings`, `hermes-settings`,
`jcode-settings`, `omp-settings`, `pi-settings`,
`deepseek-tui-settings`, `devin-settings`, `codewhale-settings`,
`smelt-settings` — all under `/api/cli-tools/`. Exceptions:
`devin-settings` is GET-only (status, no apply/remove), and
Cursor, Roo, Continue, Amp, Qwen, and OpenDesign are
guide/manual dashboard cards with no `-settings` endpoint.
Request fields vary by tool; GET the current settings first and
mirror their shape, or prefer the dashboard card.

## Manual wiring (any OpenAI/Anthropic-compatible tool)

- Base URL: `http://localhost:4623/v1`
- API key: an OpenProxy key (`POST /api/keys`, see the entry skill)
- Model: a `provider/model` id or combo name from `GET /v1/models`

Anthropic-style clients use the same base URL; OpenProxy serves
`POST /v1/messages` alongside `POST /v1/chat/completions`.

## Verify

After applying, run the tool on a trivial prompt, or check the tool's
status via `GET /api/cli-tools/all-statuses`. If the tool errors on
auth, confirm it received the OpenProxy key (not an upstream
provider key) and that `requireApiKey` expectations match.
