# Build, run, and release

How to build OpenProxy (Rust backend in `crates/`, Astro dashboard in
`web/`) from source, run it, back it up, and what CI proves per
platform. Status claims here are evidence-based: Linux is proven
locally; Windows/macOS and the Docker image had recorded green CI
runs for parts of the matrix during rounds 8–10 (2026-12-12/13),
but CI/CD is currently ignored per owner instruction and no final
all-green run is recorded, so treat non-Linux platforms as less
proven. No release is tagged yet (v0.3.0 pending owner decision).

## Prerequisites

| Tool | Why | Notes |
|------|-----|-------|
| Rust stable (≥ 1.97, the `rust-version` declared by most crates) | backend | `rustup` recommended; components `rustfmt`, `clippy` for the gates |
| Node ≥ 22.23.4 (24 verified) + pnpm 10 (`web/package.json` `packageManager`) | dashboard build, E2E harness | runtime does **not** need Node; only building `web/dist` does |
| CMake ≥ 3.22, Perl, C/C++ compiler | `btls-sys` compiles BoringSSL (grok TLS impersonation, `crates/providers`) | see per-OS table below |
| NASM | BoringSSL assembly on **Windows x86_64 only** | BoringSSL's `CMakeLists.txt` enables `ASM_NASM` only on x86/x86_64 Windows; not required on Linux/macOS |
| Chrome/Chromium (optional, runtime) | web-login capture, web providers | discovered via `OPENPROXY_BROWSER_BIN`/`CHROME_PATH`, `PATH`, well-known paths; absence is an honest error, not a silent fallback |

Per-OS native prerequisites:

- **Linux (Debian/Ubuntu):**
  `sudo apt-get install -y build-essential clang cmake perl nasm pkg-config`
  (nasm installed for toolchain uniformity; not strictly required).
- **macOS:** Xcode Command Line Tools (clang + Perl) and
  `brew install cmake`. NASM not needed (arm64/x86_64 use the system
  assembler).
- **Windows:** MSVC Build Tools (C++ workload), CMake, Strawberry
  Perl, and NASM on `PATH` (e.g. `choco install nasm strawberryperl cmake`,
  or the `ilammy/setup-nasm` action CI uses).

Cold BoringSSL compilation is the slow step (measured ~13 min on a
1.5-CPU VM under parallel load in round 5; seconds incremental).
Everything else is pure Rust (`rusqlite` is `bundled`, TLS elsewhere
is rustls/`ring`).

## Build and run from source

```sh
# 1. Dashboard (static output -> web/dist)
cd web && pnpm install --frozen-lockfile && pnpm build && cd ..

# 2. Server binary
cargo build --release --locked -p openproxy-server
# -> target/release/openproxy-server

# 3. Run (serves dashboard + /api + /v1 on one port)
DATA_DIR="$HOME/.openproxy" ./target/release/openproxy-server \
  --host 127.0.0.1 --port 4623 --web-dist web/dist
```

Open <http://127.0.0.1:4623>. First login: `INITIAL_PASSWORD` if set,
otherwise the built-in default password — remote (non-local) login
with the default is refused until the password is changed
(`crates/server/src/auth_routes.rs`), so set `INITIAL_PASSWORD` (or
change the password locally) before exposing the port.

Server CLI flags (`crates/server/src/main.rs`): `--host`, `--port`,
`--web-dist`, `--data-dir`; each overrides the matching env var.
Defaults: host `127.0.0.1`, port `4623`, web-dist `web/dist`,
data dir `$DATA_DIR`, else existing `~/.openproxy`, else existing
`~/.9router` (oracle compat), else `~/.openproxy`. The SQLite file is
`$DATA_DIR/openproxy.db`, or `$DATA_DIR/db/data.sqlite` if that
JS-layout file already exists. Shutdown is graceful on Ctrl-C and
(SIGTERM on Unix).

Secrets (`jwt-secret`, `machine-id`, `auth/cli-secret`) live in the
resolved data dir. One legacy exception is migrated automatically:
an install using the *default* data dir `~/.openproxy` (no
`--data-dir`, no `DATA_DIR`) whose secrets were created by an older
build under `~/.9router` gets those three files copied once at
startup — only where the destination file is missing, never
overwriting, mode `0600` on Unix, source left in place — so
dashboard sessions and the CLI token survive the upgrade. An
explicit `--data-dir`/`DATA_DIR` is deliberately *not* seeded from
`~/.9router` (it may be a fresh, isolated instance; a
`DATA_DIR`-configured install already kept its secrets there). To
move a main instance to an explicit directory with its identity
intact, stop the server and copy `jwt-secret`, `machine-id`, and
`auth/cli-secret` into the new directory yourself (mode `0600`)
before first start there.

Dev mode: `pnpm dev` in `web/` serves the dashboard on `:4624` and
proxies `/api`, `/v1`, `/health`, `/oauth` to a Rust server on
`:4623` (`web/astro.config.mjs`).

### Health and version endpoints

- `GET /api/health` → `{"ok": true}` (public; used by the Docker
  `HEALTHCHECK` and CI smoke test).
- `GET /api/version` → `{"currentVersion", "latestVersion",
  "hasUpdate"}` (oracle response shape) where `currentVersion` is
  the workspace product version (`CARGO_PKG_VERSION`, currently
  `0.3.0` — see "Versioning and release tagging" below) and
  `latestVersion` is from this product's own update feed: the
  GitHub `releases/latest` API for
  `quangdang46/openproxy`, cached 1 h and shared with
  `GET /api/version/update`. Serving is stale-while-revalidate:
  requests never block on the feed (background refresh, 4 s bound;
  failures negative-cached 5 min, stale success kept). `latestVersion`
  is `null` and `hasUpdate` `false` on a cold cache or when the lookup fails (offline, or no release
  published yet → GitHub 404). It deliberately does **not** compare
  against the oracle's npm `9router` package: that is a different
  product's version line and would report a permanent false update.
  The dashboard displays `currentVersion` at runtime (sidebar +
  profile), falling back to the `web/package.json` build version
  before the fetch resolves; both are the same version (CI-enforced).
  `openproxy-server --version` prints the same version, and
  `openproxy settings update --check|--apply` uses the same feed:
  apply downloads the release asset matching this platform
  (`openproxy-server-<os>-<arch>[.exe]`), verifies its GitHub
  `digest` sha256, and atomically replaces the running binary
  (keeping a `.bak`).

## Install from a GitHub release (`install.sh`)

`install.sh` at the repo root is the binary installer the
dashboard's updater UI links to
(`curl -fsSL https://raw.githubusercontent.com/quangdang46/openproxy/main/install.sh | bash`;
it is POSIX `sh`, so `| sh` works too). It consumes exactly what
`.github/workflows/release.yml` publishes on a `vX.Y.Z` tag — the
raw per-platform binary, the dashboard tarball, and `SHA256SUMS` —
and nothing else.

> **Status:** no release is published yet (v0.3.0 is untagged; see
> "Versioning and release tagging"). Until the first tag is cut,
> the installer's latest-release lookup returns 404 and it exits
> with an explicit "no published release" error rather than
> installing anything. Pinning a nonexistent `--version` likewise
> fails at download. Use Docker or the from-source build above
> until then.

```sh
curl -fsSL https://raw.githubusercontent.com/quangdang46/openproxy/main/install.sh | sh
# preview without downloading or writing anything:
curl -fsSL https://raw.githubusercontent.com/quangdang46/openproxy/main/install.sh | sh -s -- --dry-run
# pin a version / relocate the install:
./install.sh --version 0.3.0 --install-dir /opt/openproxy --bin-dir /opt/openproxy/bin
INITIAL_PASSWORD='<redacted>' openproxy-server --port 4623
```

What it does:

1. Detects OS/arch (`uname`) and maps to a release asset.
   Supported: `openproxy-server-linux-x86_64`,
   `openproxy-server-linux-aarch64`, and
   `openproxy-server-macos-aarch64` (Apple Silicon) — the release
   workflow's matrix. Anything else (including macOS x86_64/Intel,
   for which no asset is built, and Windows) exits with an error
   naming the alternatives; it never downloads a wrong-arch
   binary.
2. Resolves the version: `--version X.Y.Z` /
   `OPENPROXY_VERSION`, else the GitHub `releases/latest` API for
   `quangdang46/openproxy` (the same feed `/api/version` uses).
3. Downloads `openproxy-server-<os>-<arch>`,
   `openproxy-web-dist-X.Y.Z.tar.gz`, and `SHA256SUMS` from
   `https://github.com/quangdang46/openproxy/releases/download/vX.Y.Z/`
   (curl, or wget if curl is absent) into a `mktemp` temp dir, and
   verifies both artifacts' SHA-256 against `SHA256SUMS`
   (`sha256sum`/`shasum -a 256`). A missing checksum entry, a
   mismatch, or a missing hash tool aborts before anything is
   installed. The dashboard tarball must contain only `dist/...`
   paths (it is `tar -czf ... -C web dist`) or it is rejected.
   The temp dir is registered for trap cleanup (below), so a
   failed/interrupted download, checksum, or extract leaves no
   partial artifacts behind.
4. Installs without sudo (a system-wide location is the caller's
   choice via the dir overrides, never a default):
   - `$OPENPROXY_INSTALL_DIR` (default `~/.local/share/openproxy`):
     `openproxy-server`, `web/dist/` (the extracted dashboard),
     and a `VERSION` file.
   - `$OPENPROXY_BIN_DIR/openproxy-server` (default
     `~/.local/bin/openproxy-server`): a small wrapper, because the
     binary's default `--web-dist web/dist` is cwd-relative. The
     wrapper injects `--web-dist $OPENPROXY_INSTALL_DIR/web/dist`
     only for plain server starts (no args, or only
     `--host`/`--port`/`--data-dir`); `--help`, `--version`, an
     explicit `--web-dist`, and subcommands pass through unchanged.
     If bin dir == install dir the wrapper is skipped and the
     installer prints the explicit `--web-dist` run command. It
     also warns when the bin dir is not on `PATH`.
   - On macOS it best-effort clears the quarantine attribute; the
     binary is unsigned (see release notes below).

Overrides: `--install-dir`/`OPENPROXY_INSTALL_DIR`,
`--bin-dir`/`OPENPROXY_BIN_DIR`, `--version`/`OPENPROXY_VERSION`,
plus `OPENPROXY_RELEASE_BASE_URL` (assets fetched from
`<base>/vX.Y.Z/<asset>`, for mirrors) and
`OPENPROXY_GITHUB_API_URL` (latest-release lookup endpoint);
`./install.sh --help` is the full list. `--dry-run` prints the
platform, download URLs (templated until a version is pinned or
resolved), and destinations, and makes no network requests and no
writes.

Upgrade = re-run the installer (`DATA_DIR`, default
`~/.openproxy`, is never touched). All four outputs — binary,
dashboard, wrapper, and `VERSION` — are first staged in `mktemp`
files/dirs next to their destinations (`.openproxy-server.tmp.*`,
`web/.dist.new.*`, `.openproxy-version.tmp.*`) and only then
renamed into place, with `VERSION` renamed last so it never
claims a version whose install did not complete. Every staged
path (plus the download temp dir and the `web/.dist.old.*`
holding dir for the previous dashboard) is registered for trap
cleanup on `EXIT`/`INT`/`TERM`/`HUP`: a failure or interruption
at any phase — including a disk-full download, extract, or staged
copy — removes exactly the partial staged artifacts that run
created and, for any pre-rename failure, leaves the previous
install fully intact. Cleanup never deletes pre-existing files
(staged paths come from `mktemp`, never from a predictable name),
restores the previous dashboard if the dashboard swap was
interrupted mid-rename, and refuses to overwrite a destination
that is a pre-existing directory. Long-running phases run under
`wait` so a `TERM` sent to the installer process alone (not just
Ctrl-C to the process group) also interrupts and cleans up
promptly. Two honest limits: a rename failure after an earlier
rename already landed does not roll that earlier output back
(only the dashboard swap and `VERSION` are protected as above),
and `SIGKILL`/power loss cannot run traps, so a staged temp left
by those must be deleted manually (it is inert). Note the
in-app/CLI self-updater (`openproxy-server settings update
--apply`) replaces only the
binary, not `web/dist`; re-run `install.sh` to refresh both.
Uninstall = remove the install dir and the bin-dir wrapper.

Windows: the release publishes
`openproxy-server-windows-x86_64.exe`; `install.sh` deliberately
does not install it. Manual equivalent: download the `.exe`,
`openproxy-web-dist-X.Y.Z.tar.gz`, and `SHA256SUMS` from the
release, verify the hashes, extract the tarball, and run
`openproxy-server-windows-x86_64.exe --web-dist <extracted>\dist --port 4623`.
The Windows binary is unsigned.

### Local release dry-run (no tag, no upload)

The exact artifact layout a release publishes — and that
`install.sh` consumes — can be reproduced and tested locally
without tagging. Asset names: `openproxy-server-linux-x86_64`
(plus `-linux-aarch64`, `-macos-aarch64`,
`-windows-x86_64.exe` from their native runners),
`openproxy-web-dist-X.Y.Z.tar.gz` (a single top-level `dist/`,
i.e. `tar -czf ... -C web dist`), and `SHA256SUMS` in plain
`sha256sum` format (`<hex>  <asset-name>`, one line per asset,
bare filenames — that is what `install.sh` parses).

```sh
# build
(cd web && pnpm install --frozen-lockfile && pnpm build)
cargo build --release --locked -p openproxy-server
./target/release/openproxy-server --version   # must print X.Y.Z
node .github/scripts/check-version.mjs vX.Y.Z

# stage a fake release under /tmp (never in the repo tree)
rel=/tmp/openproxy-fake-release/vX.Y.Z
mkdir -p "$rel"
cp target/release/openproxy-server "$rel/openproxy-server-linux-x86_64"
tar -czf "$rel/openproxy-web-dist-X.Y.Z.tar.gz" -C web dist
(cd "$rel" && sha256sum openproxy-server-* openproxy-web-dist-*.tar.gz > SHA256SUMS)

# install + upgrade + tamper test in sandboxes (file:// base URL)
OPENPROXY_RELEASE_BASE_URL="file:///tmp/openproxy-fake-release" \
  ./install.sh --version X.Y.Z \
  --install-dir /tmp/op-test/share --bin-dir /tmp/op-test/bin
/tmp/op-test/bin/openproxy-server --version
# re-run the same command = upgrade-in-place test; corrupting one
# hex digit in SHA256SUMS (or one byte of an asset) must make the
# installer abort with "SHA-256 mismatch" and install nothing.
```

The automated equivalent — fake-release fresh install, upgrade,
same-version re-run, bin-dir == install-dir, wget fallback,
tamper rejection, plus simulated disk-full (partial-write ENOSPC
PATH shims for curl/cp/tar/cat/mv/mktemp) and `INT`/`TERM`/`HUP`
interruption at each phase, asserting no staged-temp leftovers,
an intact previous install, and untouched pre-existing sentinel
files — is `tests/install.test.sh`:

```sh
sh tests/install.test.sh                    # installer under sh
INSTALLER_SH=bash sh tests/install.test.sh  # installer under bash
```

The shims simulate the failure modes; they are not a real full
filesystem, and the synthetic assets prove installer behavior,
not that a fresh HEAD binary installs (rebuild and re-run the
manual dry-run above at tag time).

### Release profile and binary size

Root `Cargo.toml` sets exactly one release-profile override:

```toml
[profile.release]
strip = "symbols"
```

Everything else stays at Cargo's release defaults
(`opt-level = 3`, `debug = 0`, `incremental = false`,
`codegen-units = 16`, `panic = "unwind"`, no LTO). The profile
applies to every release build — local, Docker, and the release
workflow's `cargo build --release --locked -p openproxy-server`
— with no packaging step involved.

Measured round 28 (2026-12-13) on the existing linux x86_64
release artifact at `90a6406` (identical size to the RC-sweep
binary recorded in `docs/releases/v0.3.0.md`), by stripping
copies of that binary; no rebuild was needed or done, because
`strip = "symbols"` changes only symbol-table emission, not
codegen:

| Variant | Bytes | Δ vs base | gzip -9 |
|---------|------:|----------:|--------:|
| base (defaults, unstripped) | 54,889,872 (52.3 MiB) | — | 20,285,677 |
| `strip --strip-debug` (≈ `strip = "debuginfo"`, see below) | 53,402,632 | −2.7% | not measured |
| `strip --strip-all` (= `strip = "symbols"`, applied) | 45,176,080 (43.1 MiB) | −17.7% | 18,923,817 (−6.7%) |

Where the bytes are (base binary, `readelf -S`/`size -A`):
`.text` 34,003,105 B, `.rodata` 3,896,164 B, `.eh_frame`
2,425,012 B, `.gcc_except_table` 2,369,612 B, and the symbol
tables `.strtab` 7,831,864 B + `.symtab` 1,883,048 B ≈ the
9,713,792 B saved. There are no `.debug_*` sections
(`debug = 0` is already the release default), so Cargo's
`strip = "debuginfo"` would save ~nothing here — the GNU
`--strip-debug` row above additionally prunes symbol-table
entries, which Cargo's option does not. Symbol-name
attribution (`nm -S`, crude: generic instantiations credit the
workspace crate named in the symbol) puts ~16.4 MB of symbol
bytes in `openproxy-server`, ~2.9 MB in `openproxy-providers`,
~7.0 MB in Rust dependencies, and ~4.7 MB in native code
(BoringSSL, bundled SQLite) that no Rust profile knob touches.
The stripped binary's loaded sections are byte-identical in
size (`size`: text 44,247,496 B, data 923,488 B, both
variants) and `--version`/`--help` behave identically, so
startup and runtime performance are unaffected by
construction; a timed startup delta was not claimed because
the shared-CPU sandbox was under sibling-worker load.

Debuggability tradeoff, verified with a throwaway panic
binary: a stripped binary's `RUST_BACKTRACE=1` output loses
frame names (empty frame list), while the panic message with
file:line is retained (it lives in `.rodata`). The dev/test
profiles are untouched. When symbols are needed from a
release build, override per-invocation:
`CARGO_PROFILE_RELEASE_STRIP=false cargo build --release
--locked -p openproxy-server`.

Measured round 30 (2026-12-13) at `ba3f79d`, after the
round-29 dedup (`4721c64`: boxed `precise_chat_attempt`
future, removing 7 LLVM clones totalling 793,979 B of poll
symbols). Both variants were real
`cargo build --release --locked -p openproxy-server` builds
(linux x86_64, `-j2` to bound RAM) into separate scratch
target dirs cloned from the retained release tree; the
target-dir path change invalidated fingerprints, so each
build recompiled all 281 crates including the BoringSSL
native build — i.e. both are cold-build numbers, on a
1.5-CPU VM under sibling-worker load (available RAM
~0.3–2.6 GiB during the builds), so the wall times are
noisy and the thin-LTO build finishing sooner must **not**
be read as LTO being faster:

| Variant | Bytes | Δ vs round-28 stripped | gzip -9 | Cold build |
|---------|------:|------------------------:|--------:|-----------:|
| round-28 stripped (`90a6406`, for reference) | 45,176,080 (43.1 MiB) | — | 18,923,816 | not rebuilt |
| baseline `ba3f79d` (`strip = "symbols"`, applied profile) | 42,225,560 (40.3 MiB) | −2,950,520 (−6.5%) | 17,713,234 (−6.4%) | 26m13s |
| baseline + `CARGO_PROFILE_RELEASE_LTO=thin` (throwaway) | 41,879,928 (39.9 MiB) | −3,296,152 (−7.3%) | 17,726,333 (−6.3%) | 20m06s (noisy, see above) |

The baseline delta is not an isolated A/B of the dedup
commit alone (the version warm-up and other round-29
changes are also in `ba3f79d`), but the section movement
matches the dedup mechanism: `.text` 34,003,105 →
31,427,361 B (−2,575,744 B, more than the 793,979 B of
direct clones, consistent with caller futures shrinking
once the large future is boxed), `.gcc_except_table`
−225,472 B, `.eh_frame` −65,568 B, `.rodata` −45,056 B.
Startup/RSS (baseline, `OPENPROXY_UPDATE_CHECK=0`, fresh
data dir): `--version` median ~6.3–6.4 ms over 20 runs;
process start to `GET /api/health` 200 was ~78 ms on the
first (DB-init) trial and 13.4–14.0 ms warm; VmRSS
16,924–17,560 kB 0.5 s after health.

Measured round 38 (2026-12-14): the stripped binary had
grown to 42,836,864 B at `bdc4a71` (+834,688 B vs the
round-36 fresh build of 42,002,176 B recorded in
`docs/releases/v0.3.0.md`). Attribution (`size -A` +
`nm -S` on `libopenproxy_server.rlib`): the round-37 CSP
inline-script scanner is not the bloat — `csp_inline_script_hashes`
is 5,304 B and its helpers (`find_end_tag`,
`is_hashable_script_type`, `contains_case_insensitive`,
`normalize_newlines`, `csp_phase2_report_only_policy`)
total ~3.3 KB, one copy each; the headroom isolation code
is likewise ~21 KB. The growth is codegen-unit cloning of
large `async fn` poll state machines in the server crate
(794 duplicated symbol names, ~3.97 MB of excess over one
copy in the rlib), the same mechanism as the round-29
`precise_chat_attempt` dedup: adding code reshuffles CGU
partitioning/inlining and clone counts move by far more
than the added code. Trim applied (round 38, behavior
identical, one allocation per call): boxed
`#[inline(never)]` wrappers returning
`Pin<Box<dyn Future + Send>>` for the four most-cloned
attempt-path futures in `crates/server/src/lib.rs` —
`v1_images_attempt` (5 copies, 299,691 B),
`refresh_v1_target_connection` (7 copies, 286,431 B),
`v1_chat_attempt` (7 copies, 263,613 B), and
`prepare_target_credentials` (7 copies, 98,272 B); each
`*_inner` poll now exists exactly once in the rlib, whose
text symbols fell 14,254,841 → 11,517,559 B. Resulting
release binary (`cargo build --release --locked
-p openproxy-server -j2`, scratch target dir, sibling
round-38 CSP edits also in tree): 39,734,784 B
(−3,102,080 B, −7.2% vs `bdc4a71`; −2,267,392 B vs
round 36), gzip -9 17,892,956 → 16,715,609 B (−6.6%).
Section movement matches the mechanism: `.text`
31,964,913 → 29,226,033 B, `.gcc_except_table`
−224,656 B, `.eh_frame` −61,344 B, `.rodata` −45,056 B.
The next clone excess named here was trimmed in round 39:
`models_extra_routes::model_test_post` (4 copies, 280,740 B),
`precise_dispatch::precise_media_generate` (5 copies,
278,062 B), `chatgpt_image_one` (5 copies, 255,436 B), and
`refresh_kiro_oauth_connection` (8 copies, 179,802 B) were
boxed the same way (direct poll excess targeted: 780,825 B).
Cold release measurement round 40 (fresh target dir,
`cargo build --release --locked -p openproxy-server -j2`,
31m03s with sibling load): **39,428,352 B (37.60 MiB)**,
gzip -9 16,520,915 B, `.text` 29,068,081 B — −306,432 B
(−0.77%) vs round 38, −2,797,208 B (−6.62%) vs the
round-30 baseline; strip verified (extra manual strip
removes 8 B). Warm startup to `/api/health` ~33.9 ms
median with the real dist, idle VmRSS ~16.3–17.1 MB.
Next known clones:
`uc_web_media`, `v1_audio_transcriptions_attempt`,
`muse_web_media`, `veo_free_generate`.

Round 41 boxed the audio attempts (`v1_audio_speech_attempt`,
`v1_audio_transcriptions_attempt`): binary 39,428,352 ->
38,529,792 B; `uc_web_media`/`muse_web_media`/`veo_free_generate`
were already single-copy by then and boxing them measured
+307,072 B, so that was reverted. Round 42 measured the next
three candidates the same way (`nm -S` on
`libopenproxy_server.rlib`, baseline `07034b3` = round-41 Rust:
binary 38,529,792 B, `.text` 28,261,553 B, rlib text symbols
10,546,755 B, duplicate excess 926,023 B):
`generic_oauth_routes::exchange_and_map` (2 copies, excess
53,519 B), `build_v1_llm_models_uncached` (3 copies, excess
45,834 B), and `run_v1_rotation` over the embeddings closure
(3 copies, excess 40,438 B). Boxing all three with the usual
`#[inline(never)]` `Pin<Box<dyn Future>>` wrapper collapsed each
to one copy and cut duplicate excess to 712,695 B, but CGU
reshuffling grew other poll machines by more: binary
38,959,360 B (+429,568 B), `.text` +406,080 B. Subsets were no
better: oauth-only 38,549,120 B (+19,328 B), models+embeddings
39,062,912 B (+533,120 B). All three were therefore reverted —
at ~140 KB of targeted excess the reshuffle noise (±400 KB)
dominates, unlike the round-38/39/41 trims. Revisit only
bundled with a larger trim or after the tree changes materially,
and re-measure then; do not box these on clone counts alone.

Evaluated and **not** applied:

- `lto = "thin"` — measured round 30 (table above) and
  rejected: only −345,632 B (−0.82%) against the baseline,
  and the shipped/download size actually grows (gzip -9
  +13,099 B, +0.07%). `.text` grows by 121,088 B; the net
  saving comes from `.gcc_except_table` (−359,872 B),
  `.rela.dyn`, `.eh_frame`, and `.data.rel.ro`. Startup
  and RSS were indistinguishable from baseline
  (start-to-health 13.7 ms warm median, VmRSS
  17,576–18,340 kB, `--version` median 6.37 ms), and no
  runtime-performance measurement was taken, so there is
  no measured benefit to offset making every release
  build on every platform pay the thin-LTO link (and
  re-run it on any crate change). Revisit only with a
  measured runtime win, not for size.
- `lto = "fat"` and `codegen-units = 1` — still deferred,
  unmeasured. They remain the knobs that could shrink
  `.text` further, but each needs another cold release
  rebuild, and during the round-30 builds available RAM
  repeatedly fell below 1 GiB under sibling-worker load
  (the baseline `openproxy-server` rustc alone reached
  ~1.2 GiB RSS), so a fat-LTO or single-codegen-unit link
  risked OOMing unrelated work. To measure on an idle
  machine, build each variant into a scratch target dir
  (not `/tmp` if that is a small tmpfs) and compare size,
  gzip size, build time, peak RSS, and startup:
  `CARGO_PROFILE_RELEASE_LTO=fat CARGO_TARGET_DIR=<scratch>
  cargo build --release --locked -p openproxy-server`
  (likewise `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1`).
  Adopt only with those numbers recorded here; note the
  thin-LTO result above — judge by gzip size as well as
  raw bytes.
- `panic = "abort"` — rejected on semantics, not size. It
  would shrink unwind tables, but today a panic in a request
  task only kills that task/connection (tokio `JoinHandle`
  error; no `catch_unwind` exists in `crates/`); with abort,
  any handler panic kills the whole gateway. That robustness
  regression is not worth a few percent. (`.eh_frame` would
  partly remain anyway for the C++ BoringSSL code.)
- `opt-level = "s"` / `"z"` — rejected: trades away speed in
  the JSON/crypto/compression hot paths of a gateway for
  size, the wrong direction for this product; `"z"` also
  disables loop vectorization. `opt-level = 3` stays.
- Explicit `debug = 0` / `incremental = false` — no-ops
  (already release defaults, confirmed by the absence of
  `.debug_*` sections); not written, to keep the profile to
  the one meaningful line.

## Performance regression guard

`scripts/perf-guard.mjs` guards per-request handler cost on the
hot endpoints against `scripts/perf-baseline.json`. It is a
regression guard, not a load test: requests are sequential
(concurrency 1) after warmup, against an in-process mock
OpenAI-compatible upstream, so the numbers isolate gateway
overhead from upstream latency and from concurrency effects.
Each endpoint is measured in seven interleaved rounds
(`--rounds`) and the reported percentiles are the medians of
the per-round values, so a CPU burst from neighbouring work
on a shared host cannot by itself move the result. Measured
requests use a raw `node:http` client with an explicit
`Accept-Encoding: gzip` — the wire path real browser/SDK
clients take — counting wire bytes without decompressing or
JSON-parsing the body, so client-side decompress+parse cost
(~11 ms of the ~14 ms fetch-observed median for the ~513 KB
decoded `/v1/models` body, round-54 probing) does not drown
the ~1–2 ms cached handler+transfer being guarded. The seeded
connection is given `providerSpecificData.enabledModels`
(via `PUT /api/providers/{id}`; create resets psd from the
node row for compatible nodes) so `/v1/models` is cacheable:
without it, a compatible-node connection makes every build
consult the upstream `/models` endpoint, bypassing the
exact-key body cache in `crates/server/src/v1_models_cache.rs`
entirely.

```sh
cargo build --release --locked -p openproxy-server
node scripts/perf-guard.mjs            # compare vs baseline
node scripts/perf-guard.mjs --json     # machine-readable report
node scripts/perf-guard.mjs --update-baseline   # regenerate baseline
```

By default it boots `target/release/openproxy-server` (falling
back to `target/debug/`, or `--bin <path>` /
`OPENPROXY_PERF_BIN`) on a loopback port with a throwaway data
dir, seeds one provider node, connection, and API key through
the dashboard API, and measures `GET /api/health`,
`GET /api/version`, `GET /api/settings`, `GET /api/providers`,
`GET /v1/models`, `POST /v1/chat/completions` (non-streaming
and streaming), and `GET /api/usage/stats` — reporting p50/p95/
p99, error rate, and wire bytes per endpoint. `--base-url <url>` (or
`OPENPROXY_PERF_BASE_URL`) measures an already-running server
instead; seeding still runs, so point it only at a throwaway
instance. Exit codes: `0` within tolerance, `1` regression,
error-rate or wire-bytes breach, or baseline drift (an endpoint
measured but not in the baseline, vice versa, or a baseline
entry without `wireBytes`), `2` usage/setup failure.

The pass threshold per endpoint is
`max(baselineP95 * p95Multiplier, baselineP95 + p95FloorMs)`,
with the checked-in tolerance `p95Multiplier = 3`,
`p95FloorMs = 40`, `maxErrorRate = 0.01`. That is deliberately
generous: on a shared-CPU sandbox or CI runner, trivial
endpoints show periodic scheduling stalls (observed at
~50 ms under parallel build/test load) that have nothing to
do with handler cost, and the guard must not flake on them;
it exists to catch order-of-magnitude handler
regressions (a lost cache, an accidental N+1, a blocking call
on the request path), which clear a 3x/+40 ms bar easily.
Wire bytes are guarded separately at
`max(baselineWireBytes * 4, baselineWireBytes + 64 KiB)` —
generous enough for catalog growth, tight enough to catch a
lost precompressed gzip variant (`/v1/models` ~15 KB → ~513 KB
is 33x) even when loopback latency barely moves.
`--tolerance-scale <x>` (or `OPENPROXY_PERF_TOLERANCE_SCALE`)
multiplies every threshold — below `1` tightens it (a scale of
`0.01` is the quick way to prove the guard can fail), above
`1` loosens it on a known-noisy host.

Regenerate the baseline only on a quiet host, with a release
binary built from the tree being committed, and review the
diff: a baseline captured under load silently loosens every
threshold (under sustained parallel load every endpoint's
p95 inflated by an order of magnitude in the round-32
measurements, median-of-rounds notwithstanding). For the
same reason, a guard run under heavy parallel load can fail
without any regression; re-run on a quiet host, or loosen
with `--tolerance-scale`, before treating it as a finding. The baseline file records when and how it was
generated (platform, Node version, binary profile).

Measured 2026-12-15 (round 54) on the shared-CPU sandbox in
a quiet window between sibling builds (existing release
binary built 2026-12-14, not rebuilt for the measurement —
the perf-path sources `v1_models_cache.rs`,
`conditional_json.rs`, `models_routes.rs`, and
`providers_routes.rs` are unchanged since that build, but
three unrelated crate commits since are not in the binary;
sequential latency including body transfer, excluding client
decompress/parse per the methodology above, so these are
upper bounds on handler cost, not handler timings). The
baseline was regenerated in round 54 after the harness fix
below (previously round 33, after the `TCP_NODELAY` fix);
these are the checked-in baseline values
(`scripts/perf-baseline.json`), response = wire bytes:

| Endpoint | p50 (ms) | p95 (ms) | Response |
|----------|---------:|---------:|---------:|
| `GET /api/health` | 0.46 | 0.51 | 11 B |
| `GET /api/version` | 0.45 | 0.50 | 65 B |
| `GET /api/settings` | 0.70 | 0.83 | ~1.7 KB |
| `GET /api/providers` | 0.67 | 0.87 | ~0.6 KB |
| `GET /v1/models` | 0.83 | 1.31 | ~15 KB gzip (~513 KB decoded) |
| `POST /v1/chat/completions` | 2.31 | 2.89 | ~0.3 KB |
| `POST /v1/chat/completions` (stream) | 1.61 | 2.03 | ~0.4 KB |
| `GET /api/usage/stats` | 1.11 | 1.39 | ~0.4 KB gzip |

Two readings worth knowing. The pre-round-54 `/v1/models`
baseline (p50 48.36 ms) did **not** measure the cached
catalog: the seeded compatible-node connection had no
`enabledModels`, so every request bypassed the body cache,
fetched the mock upstream's `/models`, and rebuilt the list
(round-54 probing: 10/10 requests hit the upstream; even a
`304` revalidation cost ~36 ms because the body was rebuilt
before the conditional check). The earlier explanation here
— that the perf-guard client sent no `Accept-Encoding:
gzip` and transferred the ~513 KB identity body — was also
wrong: Node's `fetch` sends `accept-encoding: gzip, deflate`
by default and decompresses transparently, so the wire body
was already the ~15 KB gzip variant and the recorded
513,249 "responseBytes" was the decoded length. With
`enabledModels` seeded and the raw gzip client, cached
`/v1/models` measures p50 0.83 ms end-to-end on loopback,
consistent with the ~1.7 ms server-side cache-hit figures;
a fetch client that also decompresses and JSON-parses the
513 KB body observes ~14 ms median, dominated by its own
CPU. ETag revalidation returns `304` with no body
(~1.4 ms median in round-54 probing; both round 33;
rounds 34–35 extended the same
ETag/`304` + gzip treatment to the other large JSON
endpoints — `/api/models` ~399 KB -> ~35 KB,
`/v1beta/models` ~321 KB -> ~23 KB, `/api/catalog`
~100 KB -> ~14 KB — behind a bounded LRU gzip cache of
32 entries / 8 MiB, with auth checked before any `304`
and credential-bearing paths excluded). The round-32
baseline also showed a streaming-chat tail (stream p95 68.21 ms) that turned out to
be Nagle/delayed-ACK interaction, not handler cost:
`TCP_NODELAY` on accepted sockets (round 33) cut stream p95
to 2.89 ms. Both are recorded here so a future change in
either number is recognisable as a change.

## Configuration (environment variables)

Only names actually read by the code are listed. `.env.example` is
the copy-paste version for Docker/compose.

Core:

| Var | Default | Meaning |
|-----|---------|---------|
| `HOST` / `PORT` | `127.0.0.1` / `4623` | bind address/port (flags override) |
| `DATA_DIR` | see above | state directory |
| `INITIAL_PASSWORD` | built-in default | dashboard password until one is set |
| `JWT_SECRET` | generated → `$DATA_DIR/jwt-secret` (0600 Unix) | dashboard session signing |
| `API_KEY_SECRET` | oracle-compatible literal | API-key CRC; changing invalidates issued keys |
| `MACHINE_ID_SALT` | oracle-compatible literal | machine-id derivation; changing changes new keys |
| `AUTH_COOKIE_SECURE` | `false` | `true` → Secure auth cookie (also auto behind `X-Forwarded-Proto: https`) |
| `TRUST_PROXY` | `false` | `true` → trust first `X-Forwarded-For` hop for client IP and `X-Forwarded-Host`/`X-Forwarded-Proto` for SSO redirect origins; only behind a trusted proxy (a loopback proxy/tunnel hop is trusted for host/proto without it; direct remote callers' forwarded host/proto are stripped) |
| `BASE_URL`, `NEXT_PUBLIC_BASE_URL` | request origin | public base URL for OAuth callbacks/cloud sync |
| `NODE_ENV` | unset | `production` gates update/shutdown behavior |
| `OPENPROXY_HEADER_READ_TIMEOUT_SECS` | `30` | slowloris guard: complete HTTP/1 header block must arrive within this budget (`0` disables); body/stream duration is not timed out; also governs MITM proxy + OAuth callback listeners |
| `OPENPROXY_MAX_CONNECTIONS` | `1024` | simultaneous connection cap, streams included; excess connections are closed immediately (`0` = unlimited) |
| `OPENPROXY_ACCESS_LOG` | failures only | access log on stderr (`request_id=… method=… path=… status=… duration_ms=…`, query string never logged): `1` logs every request, `0` disables; every response carries `x-request-id` (inbound value honored when well-formed, else generated) |

Optional integrations: `HEADROOM_URL` (default
`http://localhost:8787`), `HEADROOM_BIN`, `SEARXNG_URL` (default
`http://localhost:8888/search`), `MITM_PORT` (default `443`),
`DISABLE_BACKGROUND_TOKEN_REFRESH`, `FETCH_CONNECT_TIMEOUT_MS`,
`CLAUDE_CLI_VERSION`, `AWS_REGION`/`AWS_DEFAULT_REGION`.

Browser automation: `OPENPROXY_BROWSER_BIN` / `CHROME_PATH`
(authoritative when set — a nonexistent path errors instead of
falling back), `OPENPROXY_BROWSER_HEADLESS` (`0`/`false`/`off` =
headed pool), `OPENPROXY_WEB_LOGIN_HEADLESS`,
`OPENPROXY_BROWSER_POOL_MAX_SESSIONS` (default 4),
`OPENPROXY_BROWSER_PROFILE_ROOT`, `OPENPROXY_BROWSER_NO_SANDBOX=1`
(root/container Chromium).

Backups: `DB_BACKUP_MAX_FILES` (default 20),
`DB_BACKUP_RETENTION_DAYS` (default 0 = no age pruning),
`DISABLE_AUTO_BACKUP`.

Model catalog auto-sync (`crates/providers/src/catalog_sync.rs`
policy, timer in `crates/server/src/models_extra_routes.rs`):
the server periodically re-syncs the models.dev catalog into
`$DATA_DIR/model-catalog.json` (the capabilities refine overlay)
when it is missing/corrupt or stale. `OPENPROXY_CATALOG_AUTO_SYNC`
(default on; `0`/`false`/`off`/`no` disables the timer — manual
`POST /api/models/catalog-sync` still works),
`OPENPROXY_CATALOG_SYNC_INTERVAL_SECS` (default 3600, minimum 60,
`0` disables; timer check period and minimum spacing between
auto-sync attempts, so it also rate-limits failure retries), and
`OPENPROXY_CATALOG_MAX_AGE_SECS` (default 86400; staleness expiry
by the catalog's `syncedAt`, else file mtime; `0` = never
expires, only a missing/corrupt catalog auto-syncs). First wake
is ~60s after startup; sync failures are logged and retried at
the next interval, the previous catalog keeps serving meanwhile,
and an etag `304` leaves the file untouched (revalidated again
after one interval). `GET /api/models/catalog-sync` reports
`autoSync`, `intervalMs`/`intervalSeconds`, `maxAgeMs`, `stale`,
`running`, `lastError`, `lastResult`, and `nextSync`; a manual
POST during a running sync returns `409`.

Update feed: the server warms the update check in the background
at startup (`warm_update_check` in `crates/server/src/misc_routes.rs`,
spawned by `main` after bind; bounded, single-flight,
negative-cached on failure) so the first dashboard load already
knows `latestVersion`/`hasUpdate` and can show the update banner
without a reload; `GET /api/version` serves the cached result
stale-while-revalidate (success 1h, failure 5m) and never waits
on the network. `OPENPROXY_UPDATE_CHECK=0` (or `false`/`off`/`no`)
opts out of the warm-up and the GET routes' background refresh —
the server then never contacts the feed on its own and
`latestVersion` stays `null`; explicit `POST /api/version/update`
and CLI `settings update --check` still run.
`OPENPROXY_UPDATE_CHECK_URL` overrides the default
GitHub `releases/latest` endpoint (custom feed serving
`{version|tag_name, downloadUrl, sha256}` JSON, or a test mock);
`OPENPROXY_UPDATE_DOWNLOAD_URL` / `OPENPROXY_UPDATE_SHA256` pin the
updater artifact directly; `OPENPROXY_UPDATE_ALLOW=1` permits
`POST /api/version/update` outside production. The legacy
`OPENPROXY_NPM_REGISTRY_URL` is still honored as a check-URL
override (deprecated). `OPENPROXY_UPDATE_DRY_RUN` /
`OPENPROXY_SHUTDOWN_DRY_RUN` are test-only.

Test/upstream seams (not for production): `OPENPROXY_OAUTH_UPSTREAM_BASE`,
`OPENPROXY_MIMO_*_BASE`, `OPENPROXY_LIVE_MODELS_BASE_URL`,
`OPENPROXY_SHUTDOWN_DRY_RUN`,
`OPENPROXY_WEB_LOGIN_LOGIN_URL`, `OPENPROXY_E2E_*` (E2E harness only).
These redirect upstream calls to mocks in tests; setting them in
production redirects real traffic.

## Backup and restore

Implemented (`crates/server/src/db_backups_routes.rs`, dashboard UI
included): JSON snapshots of the SQLite store under
`$DATA_DIR/db_backups/db_<utc>_<reason>.json`.

- `GET /api/db-backups` — list snapshots (+ retention settings)
- `PUT /api/db-backups` — create a manual snapshot
- `POST /api/db-backups/restore` `{"backupId": "<filename>"}` —
  transactional restore; a `pre-restore` safety snapshot is written
  first
- `GET /api/db-backups/export` — download store dump (re-auth gated
  when a dashboard password is set)
- `POST /api/db-backups/import` — multipart `file` (or raw JSON);
  `pre-import` safety snapshot first
- `DELETE /api/db-backups` — prune by keep-latest/retention;
  `DELETE /api/db-backups/{id}` — delete one

For a full-machine backup, stop the server (or use export) and copy
the whole `DATA_DIR` — it also holds `jwt-secret`, `machine-id`,
`auth/cli-secret`, and browser profiles, which the JSON snapshot does
not. Restore = put the directory back and start the server.

## Docker

`Dockerfile` (multi-stage: Node/pnpm web build → Rust release build
with cmake/perl/nasm → slim Debian runtime, non-root uid 10001,
`HEALTHCHECK` on `/api/health`, `STOPSIGNAL SIGTERM`) and
`docker-compose.yml` (named volume `openproxy-data`, optional
`headroom` profile) are adapted from the original 9Router packaging: same `DATA_DIR=/app/data` contract, this
product's port `4623` instead of the oracle's `20128`. The build
fails on web/workspace version drift, and on an
`OPENPROXY_VERSION` build arg that disagrees with `Cargo.toml`
(the arg stamps the `org.opencontainers.image.version` label;
CI/release always pass it). `.dockerignore` keeps docs, tests, and
repo tooling out of the build context; runtime
data and `.env` are never baked in. Compose builds locally by
default; tagged releases also publish a multi-arch
(linux/amd64 + linux/arm64) image to
`ghcr.io/quangdang46/openproxy:<version>` (plus `latest`
for non-prerelease tag pushes) — see the release workflow below.

```sh
cp .env.example .env   # set INITIAL_PASSWORD
docker compose up -d --build
curl http://127.0.0.1:4623/api/health
docker compose --profile headroom up -d   # optional sidecar
```

Not in the image: Chromium (web-login/web providers need
`OPENPROXY_BROWSER_BIN` pointing at a browser you provide),
`cloudflared` (tunnel), Headroom/PXPIPE binaries — those features
report honest unavailable errors without them, as on a bare host.
The image build was verified by the CI `docker` job in the
rounds 8–10 recorded runs; it has not been built locally in the
release dry-run (no Docker on the authoring machine).

## CI matrix (`.github/workflows/ci.yml`)

| Job | OS | What |
|-----|----|------|
| `version` | ubuntu | `.github/scripts/check-version.mjs`: workspace version == `web/package.json`, every crate inherits |
| `lint` | ubuntu | actionlint (+ shellcheck on `run:` scripts) over both workflows, hadolint over `Dockerfile` |
| `rust` | ubuntu / windows / macos | BoringSSL prereqs per OS, `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, tests (below) |
| `web` | ubuntu | pnpm frozen install, `node --test tests/*.test.ts`, `pnpm check:providers`, `pnpm build` |
| `e2e` | ubuntu | `node tests/e2e/run.mjs --no-browser` (real server + `web/dist` + mock upstreams; browser check needs playwright-core/Chromium outside the repo, see `tests/e2e/README.md`) |
| `docker` | ubuntu | image build (version build-arg) + container smoke (`/api/health`, `/api/version` == workspace version, non-root uid, OCI version label) |

Test scope per OS: Linux runs the full workspace suite
(`cargo test --workspace`). Windows/macOS run
`cargo test --workspace --lib --bins` — every crate still compiles
(incl. BoringSSL) and all in-crate tests run, including the grok
Chrome-146 JA4 ClientHello test, but integration tests under
`crates/*/tests` are skipped because several assume Unix paths,
sudo/MITM, or a local Chromium. Promote win/mac to the full suite
once the subset is green and those tests are audited per-OS; until
then do not claim full-suite parity on win/mac.

## Grok TLS on non-Linux: fallback assessment

Current state (round 5): `wreq` 0.16.5 + `wreq-util` 0.2.1 are
**unconditional** dependencies of `crates/providers`
(`grok_tls_client.rs`); there is no `cfg(target_os)` gate and no
feature flag. The client impersonates Chrome 146/macOS at the TLS
(JA4 `t13d1516h2_8daaf6152771_d8a2da3f94cd`, measured on Linux) and
HTTP/2 layers regardless of host OS — the profile is data, not host
behavior — so a Windows/macOS build that compiles should emit the
same ClientHello. That is an expectation, not a measurement: the
in-crate JA4 test running in the win/mac CI jobs is what turns it
into evidence per platform.

Failure mode today: if BoringSSL cannot build on a platform (missing
cmake/perl/nasm, unsupported target), the **whole workspace** fails
to compile — there is no degraded mode. That is deliberate (round-5
decision, documented in `grok_tls_client.rs`): no silent rustls
downgrade, because a non-impersonating client gets rejected by
Cloudflare anyway and would fake parity. The oracle behaves the same
way at runtime: absent `wreq-js` → `GrokTlsUnavailableError` → HTTP
503 `TLS_CLIENT_UNAVAILABLE`.

If a platform ever needs a build without BoringSSL, the honest
change (not implemented; needs a `crates/` edit) is a default-on
feature, e.g. `grok-tls` in `crates/providers/Cargo.toml` making
`wreq`/`wreq-util` optional, with `grok_tls_fetch` returning
`GrokTlsUnavailableError` (→ existing 503 path) when the feature is
off — mirroring the oracle's absent-`wreq-js` behavior exactly.
What must **not** be done: substituting reqwest/rustls and still
claiming Chrome JA3/JA4 parity.

## Versioning and release tagging

Single source of truth: `[workspace.package].version` in the root
`Cargo.toml` (currently `0.3.0`, aligned to the highest pre-existing
product version, `web/package.json`; the crates were `0.1.0`).
Every crate inherits it (`version.workspace = true`), so it is
build-time injected as `CARGO_PKG_VERSION` and is what
`GET /api/version`, `GET /api/version/update`, the updater,
`openproxy-server --version`, and provider version headers report.
`web/package.json` carries the same value for the dashboard build
(displayed as the pre-fetch fallback, then replaced by the runtime
`/api/version` value). `.github/scripts/check-version.mjs` enforces
the parity — workspace == web == all crates inherit — in CI on
every push/PR, in the Docker build, and against the release tag in
the release workflow. There is no other version to bump: do not
add per-crate versions.

To release `X.Y.Z`:

1. In one commit, set `[workspace.package].version` in `Cargo.toml`
   and `version` in `web/package.json` to `X.Y.Z`
   (`node .github/scripts/check-version.mjs` must pass; `Cargo.lock`
   workspace entries update on the next cargo build — commit that).
2. Land on `main` with the local verify gates green (`cargo fmt
   --check`, clippy `-D warnings`, workspace tests, web tests +
   `check:providers` + build, E2E). CI/CD is currently ignored per
   owner instruction, so do not claim a green CI matrix; the CI
   jobs above describe what would run, not a recorded pass.
3. Tag and push: `git tag vX.Y.Z && git push origin vX.Y.Z`.
   Prereleases use `vX.Y.Z-<suffix>` (no `+build` metadata; Docker
   tags cannot carry it).
4. `.github/workflows/release.yml` (adapted from the oracle's
   `docker-publish.yml`) then: re-validates tag == workspace == web
   versions; builds `openproxy-server-linux-x86_64`,
   `openproxy-server-linux-aarch64`,
   `openproxy-server-macos-aarch64`, and
   `openproxy-server-windows-x86_64.exe` on native runners (each
   smoke-tested with `--version`), plus
   `openproxy-web-dist-X.Y.Z.tar.gz`; builds and smoke-tests the
   Docker image per platform (linux/amd64 + linux/arm64, native
   runners, pushed by digest) and merges the
   `ghcr.io/quangdang46/openproxy:X.Y.Z` manifest,
   promoting `latest` only for non-prerelease tag pushes; and
   publishes the GitHub release with the binaries, dashboard
   tarball, and `SHA256SUMS`. That release is the update feed:
   `/api/version` compares against it and the updater downloads the
   platform asset, verifying the GitHub asset `digest` sha256;
   `install.sh` (see "Install from a GitHub release" above)
   downloads the same assets and verifies them against
   `SHA256SUMS`.
   Re-publishing an existing tag: run the workflow manually with
   `release_tag` (and `promote_latest` only if intended).
5. Smoke the published artifacts: `/api/health`, `/api/version`
   (reports `X.Y.Z`), dashboard login with `INITIAL_PASSWORD`, one
   `/v1` call against a configured provider, and `install.sh`
   end-to-end on Linux and macOS (`--dry-run`, then a real install
   into a scratch `--install-dir`/`--bin-dir`, then
   `openproxy-server --version` and a dashboard load) — the
   installer is only proven against a real release once one
   exists.
6. Note in release notes what CI does not prove: live provider/IdP
   credential verification, win/mac integration tests, headed
   browser login, MITM trust-store install on each OS. The macOS
   binary is unsigned (Gatekeeper quarantine on download); the
   Windows binary is unsigned too. No Docker Hub image is
   published (GHCR only) and no npm package — the oracle's npm
   channel is not this product's.
