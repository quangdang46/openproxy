# Dependency vulnerability audit — 2026-12-13

Scope: `Cargo.lock` (349 packages incl. workspace crates) and
`web/pnpm-lock.yaml` (795 package versions, 720 names) at `77e5a51f`.
Local audit only; no CI/CD changes.

## Method

### Rust
- `cargo install cargo-audit --locked` (v0.23.0) from crates.io.
  First attempt hit a 570s timeout, second filled the 512MiB `/tmp`
  tmpfs (`No space left on device`); third run with
  `CARGO_TARGET_DIR=~/.cargo/audit-target TMPDIR=~/.cargo/tmp`
  finished in 43m33s under heavy parallel load.
- Direct `git clone https://github.com/RustSec/advisory-db` and
  fetches to `api.osv.dev` timed out at the sandbox egress-approval
  step; cargo-audit's own advisory-DB fetch (cached in
  `~/.cargo/advisory-db`) is the RustSec source used below. The
  first `cargo audit` run also emitted yanked-check registry
  timeouts; the re-run used `--no-fetch` against the cached DB.
  Egress to `api.osv.dev`/`github.com` still needs an approval that
  timed out in this sandbox — noted for the owner, not needed for
  the results below.

### Web
- No `pnpm`/`corepack` on PATH; `pnpm@10.33.2` (the `packageManager`
  pin) run via `npx --yes`.
- `pnpm audit` is policy-blocked in this sandbox: registry responds
  403 `POST /-/npm/v1/security/audits/quick not permitted by policy`.
  `bun audit` also failed (connection closed; bun does not use the
  env proxy). The npm bulk-advisories endpoint
  (`POST https://registry.npmjs.org/-/npm/v1/security/advisories/bulk`)
  is permitted and was queried with every name/version parsed from
  `pnpm-lock.yaml`'s `packages:` section — same advisory data
  `pnpm audit` consumes. Exposure (prod vs dev-only) computed by BFS
  over the lockfile `snapshots:` graph from importer
  dependencies/optionalDependencies vs devDependencies.
- Fixes tested first in a scratch copy (`--lockfile-only`),
  re-audited via the same bulk endpoint, then verified with a
  scratch `pnpm install --frozen-lockfile` + `astro build` before
  applying to `web/`.

## Web results

Initial: **154 advisories** (3 critical, 47 high, 76 moderate,
28 low) across 27 packages. After fixes: **46 advisories**
(1 critical, 7 high, 27 moderate, 11 low) across 7 packages, all
blocked on a major-version upgrade or an exact upstream pin (below).

Exposure context: `web/` builds to **static** Astro output
(`output: 'static'`) served by the Rust server. Most "prod" graph
packages are build-time only (astro/vite/babel/browserslist/sharp/
svgo/terser). Several direct deps are not imported anywhere in
`web/src`, `web/scripts`, or config (express, http-proxy-middleware,
undici, node-forge, bcryptjs, jose, selfsigned, socks-proxy-agent,
sql.js, proper-lockfile, confbox — legacy JS-backend leftovers), so
their transitive trees (body-parser/qs/proxy-addr via express,
ip-address via socks) are install-time only, not reachable at
runtime. They were still patched where semver-safe.

| Package | Was | Advisories | Graph | Now | Status |
|---|---|---|---|---|---|
| @babel/core | 7.29.0 | 1 low (1) | prod | 7.29.19 | fixed |
| astro | 5.18.1 | 1 critical, 2 high, 7 moderate, 3 low (13) | prod direct | 5.18.1 | 13 remain |
| baseline-browser-mapping | 2.10.29 | 1 moderate (1) | prod | 2.11.44 | fixed |
| body-parser | 2.2.2 | 1 high, 1 low (2) | prod | 2.4.0 | fixed |
| brace-expansion | 5.0.9 | 2 high, 1 moderate (3) | dev-only | 5.1.4 | fixed |
| browserslist | 4.28.2 | 2 high (2) | prod | 4.29.6 | fixed |
| cross-spawn | 7.0.6 | 1 critical, 2 high (3) | dev-only | 7.1.2 | fixed |
| css-what | 6.2.2 | 3 moderate (3) | prod | 7.0.0 | 3 remain |
| devalue | 5.8.1 | 4 high, 3 moderate, 1 low (8) | prod | 5.9.4 | fixed |
| dompurify | 3.2.7 | 1 high, 15 moderate, 7 low (23) | prod | 3.2.7 | 23 remain |
| esbuild | 0.25.12,0.27.7 | 1 low (1) | prod | 0.25.12,0.27.7 | 1 remain |
| http-proxy-middleware | 4.0.0 | 2 high, 2 moderate (4) | prod direct | 4.2.2 | fixed |
| ip-address | 10.2.0 | 1 high, 7 moderate (8) | prod | 10.7.7 | fixed |
| js-yaml | 4.1.1 | 3 high, 1 moderate (4) | prod | 4.3.3 | fixed |
| minimatch | 10.2.6 | 2 moderate (2) | dev-only | 10.2.6 | 2 remain |
| node-forge | 1.4.0 | 8 high, 7 moderate, 7 low (22) | prod direct | 1.4.4 | fixed |
| postcss-selector-parser | 6.1.2 | 1 moderate, 1 low (2) | prod | 6.1.6 | fixed |
| proxy-addr | 2.0.7 | 1 critical (1) | prod | 2.0.8 | fixed |
| qs | 6.15.1 | 4 moderate (4) | prod | 6.17.2 | fixed |
| sharp | 0.34.5 | 3 high (3) | prod | 0.34.5 | 3 remain |
| smol-toml | 1.6.1 | 1 high, 1 moderate (2) | prod | 1.9.1 | fixed |
| source-map-js | 1.2.1 | 1 high (1) | prod | 1.3.0 | fixed |
| svgo | 4.0.1 | 2 high, 1 moderate (3) | prod | 4.1.0 | fixed |
| terser | 5.47.1 | 1 moderate (1) | prod direct-dev | 5.51.4 | fixed |
| undici | 7.25.0 | 10 high, 14 moderate, 5 low (29) | prod direct | 7.30.5 | fixed |
| vite | 6.4.2 | 1 high, 5 moderate, 1 low (7) | prod | 6.4.6 | fixed |
| zod | 3.25.76 | 1 high (1) | prod | 3.25.76 | 1 remain |

### Fixes applied (web)
- Direct, within declared ranges (`pnpm update --lockfile-only
  undici node-forge http-proxy-middleware terser`):
  undici 7.25.0→7.30.5, node-forge 1.4.0→1.4.4,
  http-proxy-middleware 4.0.0→4.2.2 (+httpxy 0.5.1→0.5.6),
  terser 5.47.1→5.51.4. `package.json` ranges bumped by pnpm to
  `^7.30.5` / `^1.4.4` / `^4.2.2` / `^5.51.4`.
- Transitive, via `pnpm.overrides` in `web/package.json`, each
  patched version inside every parent's declared range:
  `@babel/core ^7.29.1`, `body-parser ^2.4.0`,
  `brace-expansion ^5.0.12`, `browserslist ^4.28.7`,
  `cross-spawn ^7.1.1`, `devalue ^5.9.3`, `ip-address ^10.7.4`,
  `js-yaml ^4.3.2`, `postcss-selector-parser ^6.1.5`,
  `proxy-addr ^2.0.8`, `qs ^6.16.1`, `smol-toml ^1.8.1`,
  `source-map-js ^1.2.2`, `svgo ^4.1.0`, `vite ^6.4.4`.
  Resolved e.g. devalue 5.8.1→5.9.4, proxy-addr 2.0.7→2.0.8
  (critical IP-spoofing), qs 6.15.1→6.17.2, vite 6.4.2→6.4.6,
  js-yaml 4.1.1→4.3.3, ip-address 10.2.0→10.7.7.
  Side effects: @babel/* family moved together to 7.29.17-19,
  svgo 4.1.0 pulled css-select 6.0.0/css-what 7.0.0 (upstream's
  own requirement), caniuse-lite/baseline-browser-mapping data
  refresh. Lockfile diff 511 lines, 44 package versions changed.
- Rejected: blanket `pnpm update` of all direct deps (4362-line
  lockfile diff; pulls react-is 19.3.1 against pinned react 19.2.7,
  marked/recharts/sql.js feature bumps unrelated to advisories).

### Residual web risk (not fixed here)
- **astro 5.18.1 — 13 advisories (1 critical, 2 high).** All fixes
  are in astro 6.x/7.x (`<6.1.6` … `<=7.4.6`); no patched 5.x.
  Critical GHSA-26w7-cxv4-gfx2 is RCE via AVIF image optimization;
  this site uses no `astro:assets`/`<Image>`, no server islands
  (static output), no view transitions, so the named vectors are
  not reachable in the shipped build — residual risk is mainly
  dev-server/build-time and future feature use. Needs a planned
  Astro 5→7 major upgrade (with @astrojs/react/tailwind majors),
  not a blind bump.
- **dompurify 3.2.7 — 23 advisories (1 high, 15 moderate).**
  Exact-pinned by monaco-editor 0.55.1 (`"dompurify": "3.2.7"`);
  fixes land through 3.5.0. It ships in the browser bundle via
  Monaco (markdown rendering). An override to `^3.5.0` would break
  Monaco's exact pin — likely API-compatible, but unverified
  against Monaco's sanitizer usage; deferred to a deliberate
  override+editor-smoke-test change or a Monaco upgrade that
  re-pins a patched dompurify.
- **sharp 0.34.5 — 3 high** (libvips/libheif/librsvg CVEs), fix
  0.35.5; astro declares `^0.34.0` (0.x caret excludes 0.35) and
  sharp is a native binary — build-time image service only, unused
  without astro:assets. Fix rides the Astro major upgrade.
- **zod 3.25.76 — 1 high** (memory exhaustion, fix 4.6.6);
  astro pins `^3.25.76`, zod-to-ts peers `^3`. Build/config-time.
- **css-what 7.0.0 — 3 moderate** (fix 8.1.0, major); via
  css-select/svgo, build-time CSS parsing of repo stylesheets.
- **esbuild 0.27.7 — 1 low** (Windows dev-server file read, fix
  0.28.1); astro declares `^0.27.3`. Dev-only.
- **minimatch 10.2.6 — 2 moderate** (fix 11.0.8, major);
  dev-only via eslint.

## Rust results

Initial: **16 vulnerabilities** in 6 crates, plus 1 unmaintained
warning. Advisory DB: 1641 advisories, last commit `9af89d8d`,
updated 2026-12-11. After fixes: **2 vulnerabilities** (both need a
major-version migration) + the unmaintained warning.

| ID | Crate | CVSS | Patched | Title |
|---|---|---|---|---|
| RUSTSEC-2026-0620 | curve25519-dalek 4.1.3 | not scored | >=5.1.0 | Scalar Multiplication Arithmetic Bug in AVX-512 Backend |
| RUSTSEC-2026-0338 | quinn-proto 0.11.16 | not scored | >=0.11.18 | Remote peer can panic quinn-proto with zero-length STREAM frames during unordered reads |
| RUSTSEC-2026-0339 | quinn-proto 0.11.16 | not scored | >=0.11.17 | Unbounded growth of pending connection ID retirements in quinn-proto |
| RUSTSEC-2026-0340 | quinn-proto 0.11.16 | CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H | >=0.11.18 | Peer minimum ACK delay can panic quinn-proto when ACK_FREQUENCY transmission is enabled |
| RUSTSEC-2026-0341 | quinn-proto 0.11.16 | CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H | >=0.11.17 | Stream reassembly memory-exhaustion guard in quinn-proto can be bypassed |
| RUSTSEC-2026-0342 | quinn-proto 0.11.16 | not scored | >=0.11.17 | Zero-length DATAGRAM frames bypass the receive buffer limit in quinn-proto |
| RUSTSEC-2026-0523 | quinn-proto 0.11.16 | not scored | >=0.11.19 | MAX_STREAM_DATA frame can open streams beyond the stream limit |
| RUSTSEC-2026-0524 | quinn-proto 0.11.16 | not scored | >=0.11.19 | Long Retry token can panic or exhaust memory in a QUIC client |
| RUSTSEC-2026-0538 | quinn-udp 0.5.15 | not scored | >=0.5.16, <0.6.0, >=0.6.3 | Receive loop can spin after a truncated datagram |
| RUSTSEC-2023-0071 | rsa 0.9.10 | CVSS:3.1/AV:N/AC:H/PR:N/UI:N/S:U/C:H/I:N/A:N | >=0.10.0 | Marvin Attack: potential key recovery through timing sidechannels |
| RUSTSEC-2026-0285 | rustls 0.23.41 | CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:L/I:N/A:N | >=0.23.45 | TLS 1.3 handshake messages incorrectly accepted across encryption level boundaries |
| RUSTSEC-2026-0346 | rustls 0.23.41 | CVSS:3.1/AV:L/AC:H/PR:H/UI:R/S:U/C:H/I:N/A:N | >=0.23.46 | `Debug` impls for client session values expose TLS secrets |
| RUSTSEC-2026-0348 | rustls 0.23.41 | CVSS:3.1/AV:N/AC:H/PR:N/UI:N/S:U/C:N/I:N/A:L | >=0.23.46 | Brotli certificate decompression can allocate up to 1 GiB before authentication |
| RUSTSEC-2026-0349 | rustls 0.23.41 | CVSS:3.1/AV:N/AC:H/PR:N/UI:N/S:U/C:L/I:N/A:N | >=0.23.46 | Unauthenticated ServerHello can downgrade later connections to classical key exchange |
| RUSTSEC-2026-0382 | rustls-webpki 0.103.13 | not scored | >=0.103.16, <0.104.0-alpha.1, >=0.104.0-alpha.8 | Certificate verification may accept distrusted intermediates |
| RUSTSEC-2026-0381 | webpki-roots 1.0.8 | not scored | >=1.0.10 | Bundled root certificates allow trust in distrusted emSign intermediates |

### Fixes applied (Rust)
`cargo update -p quinn-proto -p quinn-udp -p rustls -p rustls-webpki
-p webpki-roots` — lockfile-only, 5 packages, 20-line diff, all
semver-compatible with existing manifest ranges:
quinn-proto 0.11.16→0.11.19, quinn-udp 0.5.15→0.5.16,
rustls 0.23.41→0.23.49, rustls-webpki 0.103.13→0.103.17,
webpki-roots 1.0.8→1.0.12. No manifest changes.

Reachability of the fixed set: rustls/rustls-webpki/webpki-roots are
the live TLS client stack (reqwest `rustls-tls` in core, gateway,
http-api, mcp, providers, server) — the handshake-boundary,
key-exchange-downgrade, and distrusted-emSign-intermediate issues
were reachable on outbound provider/IdP connections; the Debug-secret
issue needs a custom session store logging Debug output (not present)
and the Brotli issue needs the non-default `brotli` feature.
quinn-proto/quinn-udp are in the lock only via reqwest's optional
HTTP/3 support; no crate enables `http3` (`cargo tree -i quinn-proto`
is empty), so they are not compiled — updated anyway so enabling
HTTP/3 later does not inherit known DoS/panic bugs.

### Residual Rust risk (not fixed here)
- **RUSTSEC-2023-0071 rsa 0.9.10 (Marvin timing sidechannel,
  AV:N/AC:H/C:H).** Patched only in rsa 0.10 (major; direct dep in
  auth/core/providers/server, API migration needed). Reachable in
  principle: `decrypt_zed_access_token`
  (`crates/auth/src/rsa_keys.rs`) does PKCS#1 v1.5 decryption as a
  fallback after OAEP, with a caller-supplied ciphertext and the
  user's own Zed verifier key. Exploitation needs many timed
  decryption-oracle queries against a long-lived key; the key here
  is per-login-verifier rather than a server-wide decryption key,
  which limits impact, but the v1.5 fallback should be removed or
  the rsa 0.10 migration scheduled. RSA signing/verify paths
  (SAML/JWT) are not the Marvin vector.
- **RUSTSEC-2026-0620 curve25519-dalek 4.1.3 (AVX-512 scalar-mult
  arithmetic bug).** Patched only in 5.1.0 (major; pulled by
  x25519-dalek 2.0.1 in openproxy-auth, so fix rides an
  x25519-dalek major upgrade). Reachable only on AVX-512 hosts
  where the backend is selected, in the X25519 ECDH at
  `crates/auth/src/oauth/providers.rs` (`diffie_hellman` with a
  peer ephemeral public key): a wrong shared secret there fails
  AES-GCM decryption (availability/correctness), it does not by
  itself leak the static secret. Non-AVX-512 hosts unaffected.
- **RUSTSEC-2026-0543 chrono 0.4.45 unmaintained** (warning only,
  no vulnerability). Direct dep in auth/core/gateway/usage;
  plan a migration (e.g. jiff/time) separately — not a security
  fix to rush.

## Verification

- Rust re-audit (`cargo audit --json --no-fetch`, cached DB):
  16 → **2 vulnerabilities** (RUSTSEC-2026-0620 curve25519-dalek,
  RUSTSEC-2023-0071 rsa) + 1 unmaintained warning (chrono).
- `cargo test -p openproxy-core --locked` (reqwest/rustls consumer):
  **298 passed, 0 failed** with rustls 0.23.49.
- Web re-audit (npm bulk endpoint, updated lockfile):
  154 → **46 advisories** across astro, css-what, dompurify,
  esbuild, minimatch, sharp, zod (all major/pin-blocked, above).
- Scratch `pnpm install --frozen-lockfile` with the updated
  lockfile: clean (build scripts ignored for better-sqlite3/
  esbuild/sharp, as before).
- Scratch `astro build` with updated lockfile (web/src snapshot
  incl. parallel workers' in-flight changes): **249 pages built,
  exit 0**. Two earlier build attempts died under parallel-worker
  CPU/memory contention and a VM restart; the successful run took
  193.71s. The real `web/node_modules` was not touched.
- Files changed: `Cargo.lock` (20 lines), `web/package.json`
  (4 range bumps + `pnpm.overrides`), `web/pnpm-lock.yaml`
  (511 lines), this doc. No source, manifest (Rust), or CI changes.
