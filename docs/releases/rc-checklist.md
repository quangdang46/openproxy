# OpenProxy v0.3.0 — release-candidate checklist

> **Status: release candidate, not released.** Prepared round 41
> (2026-12-14) at `main` `08b023a`. No `v0.3.0` tag or GitHub
> release exists; tagging is an owner decision (see "Owner-only"
> below). Release notes draft: `docs/releases/v0.3.0.md`.
> Installer procedure: `docs/build-and-release.md`
> ("Local release dry-run").
>
> Evidence discipline: items under "Verified this round" were
> run by the round-41 checklist worker. Items under "Recorded
> evidence" cite the round-50 verification record in
> `docs/releases/v0.3.0.md` and were **not** re-run by that
> worker; re-run them at tag time against the tagged commit.

## Verified this round (round 41, 2026-12-14)

- [x] Version is `0.3.0` in both places: root `Cargo.toml`
      (`version = "0.3.0"`) and `web/package.json`
      (`"version": "0.3.0"`), read directly.
- [x] Zero git tags (`git tag | wc -l` = 0); nothing published.
- [x] `install.sh` parses as POSIX sh (`sh -n install.sh` OK;
      shellcheck not available in this sandbox, not run).
- [x] **Fake-release install/upgrade dry-run** (no tag, no
      network to GitHub, no sudo; `file://` asset base plus one
      localhost HTTP server; scratch under `/tmp`, removed
      after). Fake `v0.3.0` release packaged exactly as
      `install.sh` expects:
      `openproxy-server-linux-x86_64` (42,836,864 B, reused
      `target/release/openproxy-server`, `--version` prints
      `openproxy-server 0.3.0`),
      `openproxy-web-dist-0.3.0.tar.gz` (3,838,068 B, tarred
      from the `web/dist` found in tree, 583 files), and
      `SHA256SUMS` in `sha256sum` format. Fake older `v0.2.0`
      used a synthetic script binary + marker dashboard (the
      installer treats assets as opaque; this proves
      replacement, not old-binary compatibility). Results:
  - [x] `--help` exits 0 with usage; unknown argument exits 2;
        invalid version (`../evil`) rejected, nothing written.
  - [x] `--dry-run` (pinned and unpinned) prints the plan and
        writes nothing (install/bin dirs not created).
  - [x] Fresh install: exit 0, `VERSION` = `0.3.0`, installed
        binary SHA-256 identical to the asset, wrapper
        `--version` = `openproxy-server 0.3.0`,
        `web/dist/index.html` present (583 dist files).
  - [x] Installed server runs via the wrapper (plain start,
        `--web-dist` injected): `/api/health` OK,
        `/api/version` reports `currentVersion: 0.3.0`,
        dashboard `/` returns HTTP 200.
  - [x] Upgrade `0.2.0` (fake) → `0.3.0` over the same dirs:
        `VERSION` and wrapper `--version` move to 0.3.0 (real
        binary), old dashboard marker and a planted stale dist
        file are gone, a data-dir sentinel file is untouched.
  - [x] Idempotent same-version re-run exits 0 with
        `VERSION`/wrapper intact (proven with a synthetic-asset
        fake; the real-binary re-run needs ~3 extra 42 MB
        copies and exceeded this sandbox's 512 MiB `/tmp` tmpfs
        — see caveats. Upgrade-over-existing with the real
        binary passed above).
  - [x] Latest-release resolution: unpinned install against a
        localhost HTTP fake of the GitHub API
        (`{"tag_name":"v0.3.0"}`) resolved and installed 0.3.0.
        (A `file://` API URL does not work as a test harness:
        curl reports HTTP 000 and the installer correctly
        refuses a non-200 lookup. The real API is HTTPS; this
        is a harness artifact, not a product bug.)
  - [x] Tamper rejection, all with nothing (new) installed:
        one appended byte in the binary asset → `SHA-256
        mismatch` abort and the pre-existing install left
        byte-identical (`VERSION` unchanged); corrupted
        `SHA256SUMS` digit → mismatch abort; missing
        `SHA256SUMS` entry → refusal; nonexistent version
        (`9.9.9`) → clean failure, nothing installed.
  - Caveats: the reused binary predates HEAD `08b023a` (its
    42,836,864 B size matches the round-37 record, before the
    round-38/39 future-boxing), so this dry-run proves
    packaging/installer/upgrade/tamper behavior, **not** that a
    fresh HEAD build installs — rebuild and re-run at tag
    time. Linux x86_64 only; aarch64/macOS/Windows assets
    were not exercised. One observation from this round —
    if the staged binary copy failed mid-install (seen when
    `/tmp` filled), the prior binary/`VERSION` stayed intact
    but a partial `.openproxy-server.tmp.$$` file was left in
    the install dir (no cleanup trap covered the staged
    temp) — was fixed in round 42: all staged outputs are
    now `mktemp` paths registered for `EXIT`/`INT`/`TERM`/
    `HUP` trap cleanup, staged before any rename, with
    `tests/install.test.sh` proving cleanup on simulated
    disk-full/interruption at each phase, an intact previous
    install, and untouched pre-existing files (452 assertions
    under both `sh` and `bash`; the same harness against the
    pre-fix installer failed 50 assertions, including that
    leftover).

## Recorded evidence (round 53 record)

Latest recorded evidence is the round-53 record
(2026-12-15; earlier records superseded where counts
moved); re-run all of these at tag time and update that
table to the tagged commit. Round 53 capped SSE line
buffers at 32 MiB, fixed SAML cert serial DER encoding,
and hardened SSRF/redirect downloads, Windows traversal,
and qoder multipart headers (workspace tests 2100/0/8).
Round 52 promoted the last
call/word i18n literals: core 2,895/2,895, every residual
baseline 0, full sequential verify green (round 51 had
finished the paused WIP at core 2,878, call 16, word 2).

- [x] fmt + clippy `--workspace --all-targets -D warnings`
      clean; `cargo test --workspace`: 2100 passed /
      0 failed / 8 ignored (2083 round 52, 2073 round 51).
- [x] Web tests 178/178 (162/162 round 50, 157/157 round 49,
      156/156 round 48, 151/151 round 47); i18n complete for
      the current key set, 2,895/2,895 keys in all 34
      locale files (226 static attribute strings round 42;
      105 object-prop round 43; composed Monaco skip-link
      round 44; all 424 JSX-text literals promoted rounds
      45–47, baseline empty; ternary/logical, Astro, and
      attribute-branch baselines empty; branch/concat/
      Astro-residual baselines empty round 48; template/
      imperative baselines empty round 49; residual
      baselines all 0 round 52; static 0 / position 39 /
      core 2,839 was the round-50 record);
      Monaco skip-past-editor aria link + per-step editor
      labels; TODO/FIXME/UNKNOWN markers 0; Astro build
      249 pages.
- [x] Install harness `tests/install.test.sh` 452/452
      under dash + bash (round 42 cleanup traps).
- [x] E2E Chromium: 185/185 skip-build (186 incl. build
      check; 184 through round 43); live-mock E2E 21/21
      direct + 21/21 relay; perf-guard 8/8 (round-53 record).
- [x] Release binary 38,529,792 B (36.75 MiB) after round-41
      audio-future boxing (−898,560 B vs round 40;
      reproduced after the round-42 clone-candidate revert;
      not the binary used in the dry-run above).
- [x] Provider catalog 171/173 (qwen + topaz allowlisted),
      chat dispatch 129/129, 238 routes / 358 method
      handlers, 19 textual 501 sites (15 precise server-crate
      + 4 raw numeric-501, round-52 metric); dependency audit
      re-run fresh round 41: Rust 0 vulnerabilities /
      0 warnings / 0 yanked (advisory DB refreshed
      2026-12-14), web 0 advisories (live registry bulk
      query); see `docs/dependency-audit.md`.
- [x] One live OpenAI-compatible provider verified end-to-end
      21/21 (2026-12-13, owner-supplied key, via local relay;
      caveats in `docs/releases/v0.3.0.md`).

## Owner-only / not verified (unchecked)

- [ ] **Tag `v0.3.0` and publish the GitHub release** (owner
      decision). At tag time: rebuild from the tagged commit,
      re-run the gates above plus this dry-run, update
      `docs/releases/v0.3.0.md` date/commit, then verify
      `install.sh` once against the real published release
      (and the `ghcr.io/quangdang46/openproxy:0.3.0` image).
- [ ] **PR-review process sign-off/waiver**: work landed as
      direct commits to `main`; the GOAL Definition-of-Done
      PR clause is not met (see `docs/releases/v0.3.0.md`
      Known limitations).
- [ ] **Live-credential breadth**: providers other than the
      one verified live, OAuth/OIDC/SAML IdPs, MITM trust
      install, tunnel/Tailscale, PXPIPE/headroom real
      installs, and DOM-cookie providers
      (gemini-web/muse-web/chatgpt-web) against live sites
      are mock/fixture-proven only. Needs real credentials /
      logged-in Chromium supplied by the owner.
- [ ] **Coral contrast**: owner decision pending.
- [ ] **WAL mode**: owner decision pending (WAL + `NORMAL`
      synchronous currently shipped; see
      `docs/db-durability.md`).
- [ ] **Logo / i18n assets**: real logo asset investment and
      native-speaker i18n review pending (keys are complete;
      review has not happened).
- [ ] **`hyper-util` 0.1.22**: held at 0.1.21 (0.1.22
      partial-HTTP/2-preface behavior breaks the
      dribbled-preface test; `docs/dependency-audit.md`).
      Owner call: accept the hold, or fund the fix.
- [ ] **Non-Linux platform proof**: Windows runtime and
      macOS (incl. unsigned-binary first run) not verified
      on real machines this round; `install.sh` covers
      Linux x86_64/aarch64 + macOS Apple Silicon only, no
      Windows/macOS-Intel installer.
