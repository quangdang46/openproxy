# Security Policy

## Supported versions

| Version | Supported |
|---------|-----------|
| 0.3.0 (current release line; see `Cargo.toml`) | Yes |
| Older / pre-Rust-rebuild builds | No |

Security fixes land on `main` and ship in the next release of
the supported line. There is no separate long-term-support
branch.

## Reporting a vulnerability

Report privately through GitHub Security Advisories for this
repository:

<https://github.com/quangdang46/openproxy/security/advisories/new>

Please include:

- the affected version or commit,
- what an attacker can do (impact) and what access they need
  first (for example: unauthenticated network access, a valid
  API key, or dashboard login),
- minimal steps or a proof of concept to reproduce, with all
  real credentials removed,
- any suggested fix, if you have one.

Do **not** open a public issue, discussion, or pull request for
a vulnerability, and never include real API keys, OAuth tokens,
cookies, passwords, session secrets, or database backups in a
report, issue, or PR. If a secret was exposed while reproducing,
rotate it first and say that you did.

## Scope notes

OpenProxy is a **local-first router**: one binary serves the
dashboard and the `/v1` API on one port, and state (SQLite DB,
session/CLI secrets, backups) lives in the operator's data
directory. That shapes what counts as a vulnerability here:

- **In scope:** authentication or session bypass, API-key
  enforcement failures, stored provider credentials leaking via
  API responses, logs, or error messages, SSRF through
  provider/tunnel/fetch surfaces, path traversal in
  backup/import/file handling, injection through the dashboard
  or API, and privilege escalation between dashboard, API-key,
  and unauthenticated roles.
- **Operator responsibilities (not vulnerabilities by
  themselves):** exposing the dashboard/API beyond a trusted
  network without a reverse proxy or tunnel access control,
  weak `INITIAL_PASSWORD` values, sharing API keys, running
  with a data directory readable by other local users, and
  installing MITM CA certificates or browser profiles the
  operator does not trust. Reports that need one of these as a
  precondition should say so explicitly.
- **Provider credentials:** OpenProxy stores the provider API
  keys and OAuth/web-login sessions the operator connects, and
  forwards requests to those providers. Treat the data
  directory like a credential store: back it up accordingly
  (database export requires password re-authentication), and
  rotate provider keys if a backup or data directory leaks.
- **Third-party providers and sites** reached through OpenProxy
  (including DOM/web-cookie providers that drive a Chromium
  profile) are outside this project's control; vulnerabilities
  in them belong to their operators, but a way OpenProxy leaks
  credentials *to* them is in scope.

## Content Security Policy

HTML responses carry a `Content-Security-Policy-Report-Only`
header (never blocking) fitted to the dashboard's audited loads.
The policy, expected violation sources, and the path to an
enforcing CSP are documented in `docs/csp-rollout.md`.

## Disclosure

Please give maintainers a reasonable chance to fix and release
before public disclosure. Credit in the release notes is
available on request; say in your report how you would like to
be named, or that you prefer to stay anonymous.
