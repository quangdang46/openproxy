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

## Round 15 major upgrades — 2026-12-13 (evaluated in scratch, then APPLIED and verified)

Evaluated in a scratch copy (`/tmp/op-r15b`, since wiped by a VM
restart; web build rerun from `~/.cache/op-r15b-home/web` because
`/tmp` is a 512MiB tmpfs and a pnpm virtual-store outside the
project broke Astro 7 module resolution). No main-tree files were
changed except this section. Latest versions seen: astro 7.5.1,
@astrojs/react 7.1.10, monaco-editor 0.58.0, dompurify 3.5.1,
sharp 0.35.6, zod 4.6.7, css-what 8.1.0, esbuild 0.28.2,
minimatch 11.0.13, rsa 0.10.0, x25519-dalek 3.0.0,
curve25519-dalek 5.1.0.

### Web: Astro 5→7 set works; advisories 46 → 0

Scratch changes that were installed, tested, and built:

- `web/package.json`: `astro ^5.18.1→^7.5.1`,
  `@astrojs/react ^4.2.1→^7.1.10`, `monaco-editor ^0.55.1→^0.58.0`,
  **remove `@astrojs/tailwind`** (latest 6.0.2 peers astro ≤5 only;
  Tailwind 3 already runs via `postcss.config.mjs` +
  `@tailwind` directives in `global.css`), `engines.node
  >=20.3.0→>=22.23.4` (astro 7 requirement; Dockerfile/CI already
  node:24, but `docs/build-and-release.md` "Node ≥ 20.3" line needs
  updating when applied). Overrides: remove `vite ^6.4.4` and
  `devalue ^5.9.3` (astro 7 needs vite 8 / devalue 6), add
  `dompurify ^3.5.1`, `css-what ^8.1.0`, `css-select ^7.0.0`,
  `minimatch ^11.0.8`, `esbuild ^0.28.1`.
- `web/astro.config.mjs`: drop tailwind integration and
  `experimentalReact`; `manualChunks` object → function form
  (vite 8/rolldown rejects the object form).
- `web/src/components/MonacoEditor.tsx`: worker imports
  `monaco-editor/esm/vs/editor/editor.worker?worker` →
  `monaco-editor/editor/editor.worker?worker` (same for
  `language/json/json.worker`); monaco 0.58's exports map
  (`./*` → `./esm/vs/*.js`) breaks the old paths — this was the
  only build failure before the fix.
- Lockfile resolves: astro 7.5.1, vite 8.4.2, sharp 0.35.6
  (astro 7 optional `^0.35.4`), zod 4.6.7, dompurify 3.5.1,
  css-what 8.1.0 / css-select 7.0.0 (svgo 4.1.0 still declares
  css-what ^7 / css-select ^6, hence overrides), minimatch
  11.0.13 (eslint stayed 10.9.0; eslint 10.17.0 would also fix it
  via minimatch ^11.0.5, untested), devalue 6.0.4. The esbuild
  override made pnpm drop esbuild entirely (vite 8 optional peer
  `^0.27.0 || ^0.28.0` left unsatisfied) and the build passed
  without it; adding `esbuild ^0.28.2` as a devDependency to
  satisfy the peer is the alternative if a future vite needs it.
  Astro 6.4.8 was rejected: still sharp `^0.34.0` + esbuild
  `^0.27.3`, so it does not clear sharp/esbuild.
- Monaco 0.58.0 still exact-pins dompurify 3.4.17 (< 3.5.0), so
  the dompurify override is still required; editor runtime smoke
  test in a real browser was **not** done (build + worker chunks
  verified only).
- Verification (scratch): `pnpm install --frozen-lockfile
  --ignore-scripts` clean, no peer warnings; `node --test
  tests/*.test.ts` 40/40; `check:providers` OK; `pnpm build`
  exit 0, **249 pages**, Tailwind utilities present in dist CSS
  (`.bg-brand-coral{…}`), monaco editor/json workers bundled.
  Warnings: lightningcss `Unknown at rule: @theme` (pre-existing
  Tailwind-v4 syntax at `global.css:303`, inert under v3),
  terser chunk timings (build ~6min under parallel load).
  Bulk-advisory re-audit of the new lockfile: **0 advisories**
  (same script reproduces 46 on the current lockfile).

### Rust: rsa 0.10 + x25519-dalek 3 migration compiles; audit 2 → 0

Scratch migration (16 files, ~+203/−168 plus Cargo.lock) reached
`cargo check -j2 -p openproxy-auth -p openproxy-core
-p openproxy-providers` **exit 0** and `cargo audit --no-fetch`
on the scratch lock: **0 vulnerabilities**, only the chrono
unmaintained warning. `cargo test -p openproxy-auth
-p openproxy-providers` was still compiling when a VM restart
wiped the scratch — **test result unknown, not claimed**; server
crate and clippy were not run. Coordinator must re-apply and run
full verify. API changes required:

- Manifests: `rsa 0.9→0.10` everywhere with features
  `["getrandom","pkcs1v15","sha1"]` (auth; pkcs1v15/sha1 are now
  opt-in), `["getrandom","pkcs1v15"]` (providers, server+dev),
  `{version="0.10", features=["pkcs1v15"]}` (core, still no
  getrandom); `x25519-dalek 2→3` (auth, `static_secrets` kept;
  pulls curve25519-dalek 5.1.0, API at the one call site
  unchanged); new direct deps `getrandom = "0.4"` (auth,
  providers, server dev, core dev replacing `rand_core = "0.6"`),
  `num-bigint = "0.4"` (auth), auth `sha1 0.10→0.11`.
- `rsa::RsaPrivateKey/RsaPublicKey` (deprecated aliases) →
  `rsa::PrivateKey/PublicKey`; pkcs1 trait names
  (`DecodeRsaPublicKey` etc.) unchanged.
- `rsa::BigUint` is gone: EC math in `oidc_jwt.rs` moves to
  `num_bigint::BigUint` (one `bits()` u64 cast), JWK construction
  uses `rsa::BoxedUint::from_be_slice_vartime(&n/e)`;
  `pubkey.n()/e().to_bytes_be()` →
  `.to_be_bytes_trimmed_vartime()`.
- `rsa::rand_core::OsRng` is gone (rand_core 0.10):
  `getrandom::SysRng` + `TryRng::try_fill_bytes`;
  `CoreRng` (core) and `PoolRng` (providers) re-implemented as
  `TryRng<Error=Infallible> + TryCryptoRng`.
- Digest ecosystem: rsa 0.10 needs digest 0.11 types, workspace
  sha2 stays 0.10 for hashing; scheme type params switch to
  `rsa::sha2::Sha256/384/512` (auth sha1 bumped to 0.11 instead).
  Generics moved onto the type: `rsa::Oaep::<D>::new()`,
  `rsa::Pss::<D>::new()`, `rsa::Oaep::<D,M>::new_with_mgf_hash()`,
  `…::new_with_mgf_hash_and_label(l.as_bytes().to_vec())`.
  `Pkcs1v15Sign::new::<D>()` unchanged.

## chrono unmaintained warning (RUSTSEC-2026-0543) — evaluated 2026-12-13, kept for now

Re-audit at `76bd7fb` (`cargo audit --no-fetch`, cached DB, 1641
advisories, 341 crate dependencies): **0 vulnerabilities, 1 allowed
warning** — `chrono 0.4.45`, unmaintained, "No fixed upgrade is
available!". The advisory (`crates/chrono/RUSTSEC-2026-0543.md`,
2026-09-14) is informational only, `patched = []`, all versions
affected, and recommends jiff/time. No version bump clears it, so
clearing the warning means replacing or removing chrono. This round
evaluated that and deliberately did **not** swap it: every available
replacement changes observable behavior at existing call sites
(probe evidence below), and a partial removal from one crate would
not clear the warning while still taking the behavior risk. The
migration is planned below as its own change with an owner decision
on which divergences are acceptable.

### Usage map

Direct dependency only (no transitive consumer; `cargo tree -i
chrono` shows exactly the four workspace crates). All four declare
the identical minimal feature set — `default-features = false`,
features `std`, `alloc`, `clock` (no `serde`, no `oldtime`):
`crates/auth/Cargo.toml`, `crates/core/Cargo.toml`,
`crates/gateway/Cargo.toml`, `crates/usage/Cargo.toml`. Lockfile:
chrono 0.4.45, pulling `iana-time-zone 0.1.65` (via `clock`; also a
direct dep of usage), `num-traits 0.2.19`, `windows-link 0.2.1`.

Call sites (11 files; grouped by what chrono actually provides):

| Capability | Sites |
|---|---|
| Host-local UTC offset at an instant (`from_timestamp_millis` + `with_timezone(&Local).offset().local_minus_utc()`, fallback 0 outside chrono's range) | `auth/src/date_parse.rs` `local_offset_seconds`; `gateway/src/chat_core_file/time.rs` and `gateway/src/sse_quota/time.rs` (same helper, copied); `usage/src/account.rs` (same helper, copied) — all feeding JS `Date.parse` host-local semantics |
| Host-local wall-clock fields + offset + `%Z` (V8 `Date.prototype.toString`) | `core/src/openai_format.rs` `v8_date_to_string`; `auth/src/oauth/providers.rs` (copy of the same renderer) |
| `Local::now()` wall time | `core/src/debug_log.rs` (`%H/%M/%S`); `gateway/src/chat_core.rs` (`%H:%M:%S` log line) |
| UTC now / epoch-ms → RFC 3339 with millis + `Z` | `gateway/src/chat_core.rs` usage-detail `timestamp`; `core/src/xiaomi_key.rs` `expiresAt` from payload `expiresAtMs` (empty string outside chrono's range) |
| RFC 3339 parse → UTC | `gateway/src/stream_helpers.rs` `$date` marker revival (unparseable → `null`); `core/src/aws_sigv4.rs` `parse_rfc3339` + `$date` signing date (unparseable → epoch / `InvalidDate`) |
| Public API type | `core/src/aws_sigv4.rs` `SigningTime::Utc(chrono::DateTime<chrono::Utc>)` — chrono is part of core's public surface (workspace-internal only, `publish = false`; sole constructor outside the module is `core/tests/unit.rs`) |

Reachability / risk of keeping it: this is an unmaintained warning,
not a vulnerability — no known flaw in 0.4.45 is being carried. The
exposure is that a future chrono flaw would have no upstream fix.
Inputs reaching chrono are bounded: RFC 3339 strings from provider
payloads / `$date` markers (fixed-shape parse, no format-string
surface — all format strings are literals), epoch-ms integers, and
the host timezone. The feature set is already minimal, which limits
the compiled surface. Keeping it is safe short-term; it should not
be kept indefinitely.

### Options evaluated (scratch probe, chrono 0.4.45 vs jiff 0.2.38)

A throwaway crate (outside the repo) ran both libraries over the
exact operations above, under `TZ=Etc/UTC`, `TZ=America/New_York`,
`TZ=EST5EDT,M3.2.0,M11.1.0`, and `TZ=Asia/Ho_Chi_Minh`. Local offsets
and wall-clock fields agreed everywhere probed (including the 1900
LMT offset `+07:06:30` and POSIX-string `TZ`). The divergences are
in range, zone naming, and parse leniency:

- **jiff** (advisory-recommended; 0.2.38 is in the local cargo
  cache, builds offline with `std` + `tz-system` +
  `tzdb-zoneinfo`):
  - *Range*: `Timestamp::from_millisecond` accepts only
    `-377705023201000..=253402207200000` ms (≈ years −9999..9999,
    trimmed for offset conversion). Chrono accepts far beyond:
    e.g. `253402300800000` → `+10000-01-01T00:00:00.000Z`. Swapping
    changes behavior for instants outside ±9999, which the JS-parity
    code explicitly handles: `v8_date_to_string` renders local time
    for years 10000..~262000 today (UTC fallback only beyond
    chrono's range; test at `+275760` in `openai_format.rs`), the
    four `local_offset_seconds` copies would return 0 instead of the
    host offset for such dates, and `xiaomi_key.rs` would emit
    `expiresAt: ""` for `expiresAtMs` past 9999 instead of an ISO
    string.
  - *Zone name*: chrono's `Local` `%Z` on Linux is the numeric
    offset (`-05:00`, `+07:00`, `+07:06:30`), not an abbreviation —
    so the parenthetical in `v8_date_to_string` on non-UTC hosts is
    currently e.g. `(GMT-0500 (-05:00))`-shaped, despite the code
    comment claiming `EST`. jiff's `%Z` gives the real abbreviation
    (`EST`, `+07`, `LMT`). Arguably closer to V8, but it is an
    observable output change on every non-UTC host.
  - *RFC 3339 leniency*: jiff accepts `2015-08-30T12:36Z` (no
    seconds) where chrono rejects it — `$date` revival in
    `stream_helpers.rs` would revive instead of emitting `null`.
    Leap second `12:36:60Z`: chrono rolls to `12:37:00`, jiff
    clamps to `12:36:59` (1s difference in SigV4/`$date` paths).
    Lowercase `t`/`z`, space separator, fractional seconds, and
    invalid dates agree.
  - Feature choice also needs a decision: `tz-system` reads the
    host zoneinfo (matching chrono/libc behavior incl. POSIX `TZ`
    strings, verified above); bundling (`tzdb-bundle-always`) adds
    an embedded database the binary does not currently carry for
    this purpose (usage already embeds one via `tzdb` for quota
    schedules, a separate copy).
- **time** (0.3.55 in cache): no IANA zone database, no zone
  abbreviation, and local-offset-at-instant is a platform call
  (`UtcOffset::local_offset_at`, `local-offset` feature) rather
  than rule evaluation; range is likewise ±9999 (with
  `large-dates`). It cannot replace the local-zone rendering or
  offset-at-instant uses on its own. Rejected as a sole replacement.
- **Internal code**: the repo already owns most of the machinery —
  TZif parsing + `TimeZone::local()`/`offset_secs_at`/`parts_at` in
  `crates/usage/src/quota_schedule.rs`, POSIX footer expansion in
  `crates/core/src/tz_posix.rs`, embedded `tzdb` + `iana-time-zone`
  in usage (the Windows story). This route can preserve the ±262000
  year range and the numeric-offset `%Z` exactly, but it is not a
  drop-in: the `TimeZone` type lives in usage, which depends on
  core, so it must move down into core (auth/gateway/core cannot
  depend on usage); `TimeZone::local()` semantics differ from
  chrono/libc `Local` (invalid `TZ` falls back to the OS zone
  instead of UTC, `TZ=:/absolute/path` is not honored, an
  `/etc/localtime` that is a copy rather than a symlink may resolve
  to UTC); pre-first-transition type selection (first standard
  type) can differ from libc's LMT choice; per-call zone resolution
  re-reads tz files where chrono caches, so a cache is needed on
  the `date_parse` path; and `SigningTime` needs a new payload type
  (epoch ms is sufficient). That is a multi-crate refactor touching
  the same files other work is editing — not a smallest-safe change
  to fold into a warning cleanup.
- **Upgrade / fork**: no patched or maintained chrono release
  exists per the advisory; a fork would trade an unmaintained
  upstream for a self-maintained one. Rejected.

### Migration plan (separate change, owner decision first)

1. Owner picks the target semantics: (a) jiff, accepting the three
   divergences above as intentional changes (documented in the
   `v8_date_to_string` residual-divergence comment, which also needs
   its `EST` claim corrected either way), or (b) internal core
   timezone module, preserving current output exactly at the cost
   of owning TZif/POSIX/local-zone detection in core.
2. Either way, first pin current behavior with tests at the call
   sites above: `TZ=UTC`, `America/New_York` across both DST
   transitions, `Asia/Ho_Chi_Minh` (LMT + modern), POSIX-string
   `TZ`, invalid `TZ`; years 0999 / 9999 / 10000 / 275760 / −0001;
   `$date` inputs with no-seconds and leap-second forms;
   `expiresAtMs` at/past the 9999 boundary; SigV4 known-answer
   vectors unchanged.
3. Replace per capability, not per crate: UTC format/parse and
   `SigningTime` first (no timezone risk), then `Local::now()`
   logging, then offset-at-instant (deduplicating the four copied
   `local_offset_seconds` helpers into the replacement), then
   `v8_date_to_string` last.
4. Drop chrono from all four manifests in the same change that
   removes the last call site (a partial drop does not clear the
   audit warning), regenerate `Cargo.lock`, and confirm
   `cargo audit` reports 0 vulnerabilities and 0 warnings;
   `iana-time-zone`/`num-traits`/`windows-link` should leave the
   lockfile except where usage still needs `iana-time-zone`
   directly.

Until then: chrono 0.4.45 stays, warning accepted and tracked here.
Revisit if a chrono vulnerability is ever published (then this
becomes a security fix, not a cleanup) or when the date/time code
is next touched for another reason.

### Migration step 1 applied — chrono isolated behind `core::time_compat` (2026-12-13)

The owner-decision-free first step of the plan above is done: every
chrono call site now goes through one internal wrapper,
`crates/core/src/time_compat.rs`, and chrono is a direct dependency
of `openproxy-core` only. No behavior change is intended or taken —
each helper is a verbatim delegation to the chrono expression it
replaced — so this step needs no decision on the jiff divergences.
The audit warning is **not** cleared by this step (chrono 0.4.45 is
still in `Cargo.lock`, now via core alone); clearing it remains the
final step below.

Inventory before: 4 manifests (`auth`/`core`/`gateway`/`usage`, all
`default-features = false`, features `std`/`alloc`/`clock`) and 29
`chrono::`/`use chrono` lines across 12 files (11 source + 1 test):
host-local offset at an instant (4 copied `local_offset_seconds`
helpers), V8 `Date.prototype.toString` local rendering (2 copies),
`Local::now()` wall time (2), UTC RFC 3339 millis formatting (2),
RFC 3339 parsing (gateway `$date` revival, core SigV4), and the
public `SigningTime::Utc(chrono::DateTime<Utc>)` payload.

What changed:

- New `crates/core/src/time_compat.rs` — the workspace's only chrono
  consumer. Plain-typed helpers: `local_offset_seconds`,
  `local_parts` (wall-clock fields + offset + `%Z` name),
  `local_now_hms` / `local_now_hms_string`,
  `utc_now_rfc3339_millis`, `rfc3339_millis_from_epoch_ms`,
  `parse_rfc3339_utc_iso_millis`, and opaque `UtcInstant`
  (parse/format/epoch; sub-millisecond precision preserved).
- All 11 source call sites and the core test constructor migrated;
  the four copied `local_offset_seconds` helpers deleted in favour
  of the wrapper (plan step 3's deduplication, done early since it
  is behavior-identical). `SigningTime::Utc` now carries
  `UtcInstant`, so no chrono type is in any public API surface.
- `chrono` removed from `auth`, `gateway`, and `usage` manifests;
  `gateway` gained a direct `openproxy-core` dependency (already
  transitive via auth/usage; no cycle, no new crates). `Cargo.lock`
  diff is dependency edges only. The stale "`EST` abbreviation"
  claim in both `v8_date_to_string` comments is corrected to the
  numeric-offset `%Z` name Linux actually produces.

Equivalence evidence (tests in `time_compat.rs`, 6 tests):

- `local_offset_seconds` and `local_parts` compared field-by-field
  against the original direct chrono expressions over edge instants:
  epoch, ±1ms, pre-epoch, 2000-02-29 leap day, 1900-01-01 (LMT era),
  year 0000, 2026 US DST spring-forward/fall-back weekends,
  9999-12-31T23:59:59.999Z, +10000-01-01, year −10000, and
  out-of-range `i64::MIN`/`MAX`; fractional-ms truncation and
  saturating `f64` casts (incl. ±∞ → offset 0) pinned.
- Known answers: epoch-ms → RFC 3339 millis (`0`, `−1`,
  `+10000-01-01T00:00:00.000Z`, out-of-range → `None`); RFC 3339
  parse → UTC ISO millis (offset conversion ±, fractional truncation
  `.123456789` → `.123`, no-seconds rejected, invalid date/time
  rejected); `UtcInstant` SigV4 formatting and offset-spelling
  equality.
- One refinement of the probe notes above: on the `$date` revival
  format path a leap second is retained and formats back as
  `2015-06-30T23:59:60.000Z` (the earlier "rolls to next minute"
  held for timestamp conversion, not this path). Pinned as-is; the
  jiff clamp-to-`:59` divergence stands.
- The 6 tests pass under `TZ=Etc/UTC`, `America/New_York`,
  `Asia/Ho_Chi_Minh`, `EST5EDT,M3.2.0,M11.1.0`, and an invalid zone
  name. Full touched-crate suites: `cargo test -p openproxy-core
  -p openproxy-auth -p openproxy-usage -p openproxy-gateway`
  760 passed / 0 failed; clippy `--all-targets -D warnings` clean
  for the same four crates; rustfmt clean on touched files.

Remaining footprint and sequence: chrono 0.4.45 (+ `iana-time-zone`,
`num-traits`, `windows-link` transitives) via `openproxy-core`
only, referenced from exactly one source file. Next steps are
unchanged from the plan, now confined to that file: (1) owner picks
jiff-with-divergences vs internal timezone module; (2) reimplement
`time_compat`'s helpers on the chosen backend against the pinned
tests, updating expectations only where a divergence is accepted;
(3) drop chrono from `crates/core/Cargo.toml`, regenerate
`Cargo.lock`, confirm `cargo audit` 0 vulnerabilities / 0 warnings.

### Migration step 2 applied — internal time_compat implementation (2026-12-13, round 26)

`core::time_compat` is now an internal implementation behind the
unchanged facade: proleptic-Gregorian UTC/civil math over chrono's
full range, chrono-exact RFC 3339 parse leniency (leap-second
retention), documented `format_utc` specifier subset, and Unix
local-zone resolution replicating chrono 0.4.45 `Local` semantics
(TZ order, TZif v1/v2/v3, POSIX rules, `iana-time-zone` fallback).
Equivalence: 14 oracle tests vs chrono (sampled full-range instants,
DST transitions, parse/format batteries, all host zoneinfo files),
run under 21 TZ values + unset, all passing.

Chrono removed from core's normal deps: the Linux/macOS shipped
binary contains no chrono (`cargo tree --edges normal` clean).
Remainder, documented in module docs: chrono kept as
`cfg(windows)` dep for the single `host_offset_at` call (Windows
`Local` is kernel32 FFI; core forbids unsafe) and as
dev-dependency test oracle. `Cargo.lock` therefore still lists
chrono and the RUSTSEC-2026-0543 audit warning is **not** cleared;
clearing it needs a Windows replacement plus converting oracle
tests to known answers. Windows runtime behavior untested in this
sandbox (chrono path retained verbatim for offset).


## Round 27 update — chrono removed

Windows `host_offset` now replicates chrono 0.4.45's algorithm via direct kernel32 `GetTimeZoneInformationForYear` FFI in `core::time_compat` (no new dependency); oracle tests converted to frozen known-answer vectors. `chrono` is absent from `Cargo.toml`/`Cargo.lock` (`cargo tree -i chrono` matches nothing); `cargo audit --no-fetch`: 340 crates, 0 vulnerabilities, 0 warnings. Windows runtime unverified live (no Windows host); equivalence via transcribed algorithm + pure-logic tests + windows-gnu cross-clippy/link.

## Final audit + license inventory + SBOM — 2026-12-13 (round 30, at `ba3f79d`)

Lockfiles audited as committed at `ba3f79d`; neither lockfile was
modified by this audit. This is the full dependency closure
(all targets, dev dependencies, and every platform variant in the
pnpm lockfile), not only what ships in the release binary or the
static web bundle — exposure notes below say where that matters.

### Vulnerabilities: Rust 0, web 0

- **Rust**: `cargo audit` 0.23.0 (fetch attempted; advisory DB
  1641 advisories, last commit `9af89d8dc`, 2026-12-11),
  dependency-count 340: **0 vulnerabilities, 0 warnings**
  (unmaintained/unsound/notice all empty; chrono is gone, see
  round 27 above). Caveat: the yanked-crate registry check timed
  out in this sandbox, so yanked status is unverified; the
  advisory result itself is from the fetched DB. A `--no-fetch`
  re-run against the same DB agrees.
- **Web**: `pnpm audit` could not be run to completion here
  (`npx pnpm@10.33.2 audit` produced no output within 90s; pnpm
  is not installed on PATH). Instead the npm bulk-advisories
  endpoint (`POST registry.npmjs.org/-/npm/v1/security/advisories/bulk`,
  the data `pnpm audit` consumes, same method as the rounds
  above) was queried with every name/version in
  `web/pnpm-lock.yaml` `packages:` — **659 package versions,
  625 names: 0 advisories** (`{}`). Endpoint liveness was
  control-checked in the same session: `lodash@4.17.20` and
  `astro@5.18.1` return advisories, so the empty result is a
  real zero for the locked versions, not a dead endpoint.

### License inventory: Rust (326 external crates)

Source: `cargo metadata --locked --offline` license fields.
**All 326 external crates declare a license; 0 unknown, 0 with
mandatory copyleft** (no GPL/AGPL/LGPL-only crate). 30 distinct
expressions; the bulk is permissive dual-licensing:

| Expression | Crates |
|---|---|
| MIT OR Apache-2.0 (either order, incl. legacy `MIT/Apache-2.0` spellings) | 216 |
| MIT | 38 |
| Unicode-3.0 (incl. 2× `(MIT OR Apache-2.0) AND Unicode-3.0`) | 20 |
| BSD-3-Clause (incl. AND/OR combinations with MIT/BSD-2-Clause) | 17 |
| Apache-2.0 | 8 |
| ISC (incl. combinations) | 6 |
| Zlib (incl. combinations) | 5 |
| Unlicense OR MIT | 3 |
| Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | 3 |
| CDLA-Permissive-2.0 | 2 |
| MIT OR Apache-2.0 OR LGPL-2.1-or-later | 2 |
| BSD-2-Clause OR Apache-2.0 OR MIT | 2 |
| 0BSD / BSD-1-Clause / BSL-1.0 / MIT-0 (each in an OR with MIT/Apache-2.0) | 4 |

Flagged, no action required beyond electing the permissive arm
where offered:

- `r-efi` 5.3.0 and 7.2.0 offer LGPL-2.1-or-later as one arm of
  `MIT OR Apache-2.0 OR LGPL-2.1-or-later` — elect MIT/Apache-2.0;
  no LGPL obligation is taken on.
- `webpki-roots` / `webpki-root-certs` 1.0.12 are
  CDLA-Permissive-2.0 (permissive data license for the bundled
  root-certificate data; keep attribution notices when
  redistributing).
- The 14 workspace crates declare **no `license` field** in
  their manifests (`publish = false`); the project license is
  the root `LICENSE` (MIT). Recommendation, not done here: add
  `license = "MIT"` to `[workspace.package]` and
  `license.workspace = true` per crate so tooling does not
  report the project's own crates as unlicensed.

### License inventory: web (659 package versions)

Source: `license` fields of exact name@version matches installed
under `web/node_modules/.pnpm` (580/659), plus npm registry
metadata for the 79 locked versions not installed on this host
(all platform/optional native-binding variants: astro compiler,
satteri, sharp/libvips, rolldown, lightningcss, emnapi/wasm,
fsevents). Note the installed tree is stale relative to the
lockfile (205 extra older versions present, ignored here), so
installed-tree data was only used on exact version matches.
**0 unknown** after the registry check; no AGPL/SSPL/
UNLICENSED/SEE-LICENSE entries.

| Expression | Versions |
|---|---|
| MIT | 513 |
| ISC | 42 |
| Apache-2.0 | 35 |
| BSD-2-Clause | 15 |
| BSD-3-Clause | 12 |
| MPL-2.0 | 12 |
| LGPL-3.0-or-later | 10 |
| BlueOak-1.0.0 | 5 |
| Apache-2.0 AND LGPL-3.0-or-later (one also AND MIT) | 4 |
| CC-BY-4.0 | 2 |
| CC0-1.0 | 2 |
| 0BSD | 2 |
| `(MPL-2.0 OR Apache-2.0)`, `(MIT OR WTFPL)`, `(BSD-3-Clause OR GPL-2.0)`, `(BSD-2-Clause OR MIT OR Apache-2.0)`, `MIT AND ISC` | 1 each |

Copyleft / attribution flags (all build-time or electable):

- **LGPL-3.0-or-later, mandatory in 14 entries**:
  `@img/sharp-libvips-*@1.3.5` (10 platform variants) and
  `@img/sharp-win32-{arm64,ia32,x64}@0.35.6` +
  `@img/sharp-wasm32@0.35.6` (`AND LGPL-3.0-or-later`). These
  arrive via sharp, Astro's optional build-time image service;
  the shipped product is the Rust binary plus static web output,
  so libvips is not redistributed in the release artifact. If
  sharp/libvips binaries are ever shipped, LGPL obligations
  (license text, relink/source offer for the library) apply.
  Only the linux-x64 variant is installed on this host.
- **MPL-2.0 in 12 entries**: `lightningcss@1.33.0` + 11
  platform variants (build-time CSS tooling; file-level
  copyleft, unmodified use). `dompurify@3.5.1` is
  `(MPL-2.0 OR Apache-2.0)` — elect Apache-2.0; it does ship in
  the browser bundle via Monaco.
- `node-forge@1.4.4` is `(BSD-3-Clause OR GPL-2.0)` — elect
  BSD-3-Clause; no GPL obligation taken on.
- `caniuse-lite` (2 versions) is CC-BY-4.0 build data
  (attribution); `mdn-data` (2) is CC0-1.0; 5 packages are
  BlueOak-1.0.0 (permissive). Everything else is
  MIT/ISC/Apache/BSD/0BSD.

### SBOM generation

`scripts/generate-sbom.mjs` (Node built-ins only, no network, no
new dependencies) emits a **CycloneDX 1.5** JSON SBOM from
`Cargo.lock` + `web/pnpm-lock.yaml`:

```sh
node scripts/generate-sbom.mjs            # writes dist/sbom.cdx.json
node scripts/generate-sbom.mjs --check    # validate + summary, no write
node scripts/generate-sbom.mjs --out <path> [--no-license-enrichment]
SOURCE_DATE_EPOCH=<epoch> node scripts/generate-sbom.mjs  # reproducible
```

- Default output `dist/sbom.cdx.json` is gitignored (`dist/`);
  regenerate per release rather than committing it.
- Components carry purls (`pkg:cargo/…`, `pkg:npm/…`), lockfile
  hashes (SHA-256 for crates, SHA-512 from pnpm integrity), and
  dependency edges from the Cargo.lock dependency arrays and
  pnpm `snapshots:`/`importers:` (peer suffixes merged). The
  root component depends on the 14 workspace crates + 38 direct
  web dependencies. Dev/prod scope is not distinguished (the
  lockfiles do not record it per package), so this is a
  full-closure SBOM, not a shipped-artifact-only one.
- Licenses are not in either lockfile, so the script enriches
  locally: Rust via `cargo metadata --locked --offline`
  (workspace crates take MIT from the root `LICENSE`, marked
  with a `openproxy:license-source` property), web via exact
  matches in `web/node_modules/.pnpm`. Anything not found
  locally is `NOASSERTION`, never guessed — on this host that
  is the 79 uninstalled platform variants inventoried above
  from the registry. `--no-license-enrichment` skips both
  lookups (all `NOASSERTION`).
- The script self-validates (duplicate bom-refs, dangling
  edges, hash shape, count drift vs both lockfiles, unresolved
  edges) and exits non-zero on failure.
- Verified at `ba3f79d`: **999 components** (cargo 340 incl.
  14 workspace, npm 659), **2024 dependency edges**, hashes on
  326 crates + 659 npm packages, licenses enriched cargo
  340/340 and npm 580/659 (79 `NOASSERTION`), output 799,376
  bytes; two runs under a fixed `SOURCE_DATE_EPOCH` are
  byte-identical. This is structural validation by the
  generator plus independent JSON/count checks, not validation
  against an external CycloneDX schema validator (none
  available offline here).

## Round 31 — yanked-crate check (retry) + supply-chain pin audit — 2026-12-13 (at `a5b7472`)

Scope: `Cargo.lock` (340 packages: 326 external + 14 workspace),
all 15 `Cargo.toml` manifests, and `web/pnpm-lock.yaml` /
`web/package.json` at audit level only (no web files modified).
This closes the round-30 caveat "yanked status is unverified".
**No lockfile or manifest changes were made** — nothing found
required one (details below).

### Yanked crates: none — 326/326 checked, three methods

1. **Sparse index (primary, live)**: for each of the 301 unique
   external crate names, fetched
   `https://index.crates.io/<prefix>/<name>` (8-way concurrent,
   301/301 HTTP 200 in ~41s) and matched every locked
   name+version against the index records: **326/326 present,
   0 yanked, 0 missing, and 326/326 index `cksum` values equal
   the `Cargo.lock` checksums**.
2. **`cargo audit --no-fetch --deny yanked --json`** (cargo-audit
   0.23.0, cached advisory DB): exit 0, `warnings: {}` — no
   yanked, unmaintained, unsound, or notice warnings.
3. **Controls proving the checks detect yanking** (not dead
   endpoints): the index shows `serde 1.0.229` as
   `yanked: true`; `GET https://crates.io/api/v1/crates/serde/1.0.229`
   confirms `yanked: true` (checksum
   `4148590a…023e0ba`); a synthetic lockfile pinning exactly
   that version makes `cargo audit --no-fetch --deny yanked`
   exit 1 with a denied `yanked` warning for `serde 1.0.229`.
   The locked `serde 1.0.230` is `yanked: false` in both index
   and lockfile checksum (`8437a8b4…984f7a9`).

Caveat on method 2's fetch variant: `cargo audit --deny yanked`
**with** advisory-DB fetch also exited 0 with 0 vulnerabilities,
but emitted 325 `couldn't check if the package is yanked:
registry: request could not be completed in the allotted
timeframe` errors — i.e. in fetch mode its yanked check largely
timed out in this sandbox and the exit code alone does **not**
prove yanked-clean. The sparse-index sweep (method 1) is the
proof; do not rely on fetch-mode `cargo audit` exit status for
yanked status here. The `--no-fetch` run is fast (~1.4s) and
error-free, consistent with serving yanked data from the local
registry cache.

`cargo update --dry-run` also succeeded (crates.io index
reachable from cargo itself): 23 packages have compatible
updates available (e.g. `tokio 1.54.1→1.54.2`,
`hyper-util 0.1.21→0.1.22`, `cc 1.12.0→1.14.0`,
`indexmap 2.14.2→2.15.0`; plus two 0.x minor jumps allowed by
their parents, `rsqlite-vfs 0.1.1→0.2.0` and
`sqlite-wasm-rs 0.5.5→0.6.3`), 14 more behind latest. **Not
applied**: no yanked version or advisory forces any of them,
and a blanket 23-package update is churn with two minor-jump
risks, not a minimal safe fix. Revisit as a deliberate
dependency-refresh change with full verify.

### Advisories: Rust 0 vulnerabilities, 0 warnings

`cargo audit` (both fetch and `--no-fetch`): dependency-count
340, **0 vulnerabilities, 0 warnings** (unmaintained/unsound/
notice all empty). Advisory DB: 1641 advisories, last commit
`9af89d8dc`, 2026-12-11 — two days old at audit time; the fetch
run did not advance it past that commit, so advisories
published after 2026-12-11 are not covered by this result.

### Rust pin audit

- `Cargo.lock` is present, tracked in git, not gitignored
  (only `Cargo.lock.bak` and stray `crates/*/Cargo.lock` are
  ignored; no stray per-crate lock exists), lockfile
  `version = 4`. `cargo metadata --locked --offline` resolves
  cleanly: 340 packages, 14 workspace members, 340 resolve
  nodes — lockfile and manifests are consistent.
- All 326 external packages come from the single source
  `registry+https://github.com/rust-lang/crates.io-index` and
  carry a 64-hex SHA-256 `checksum` (0 missing); every checksum
  matches the live sparse index (above). No git dependencies,
  no `[patch]`/`[replace]` sections, no `.cargo/config.toml`
  source replacement or vendoring (repo or `~/.cargo`).
- The only `path` dependencies are the 41 internal workspace
  edges (`../<crate>` and one self-reference for
  `openproxy-auth` test fixtures). Release builds pin to the
  lockfile: `cargo build --release --locked` in `Dockerfile`
  and `docs/build-and-release.md`.
- Manifest version specs (127 across 15 manifests): 61 `x`,
  62 `x.y`, 3 `x.y.z` (all implicit-caret), 1 prerelease
  (`ed448-goldilocks = "0.14.0-pre.15"` in `crates/auth`).
  **Zero wildcards, zero ranges, zero `~`/`=` pins** — ranges
  are as tight as caret allows, and the lockfile is the pin.
- Prerelease versions in the lock: `ed448-goldilocks
  0.14.0-pre.15` (direct, above) and `wreq-rt 0.2.2-rc.4`
  (transitive via `wreq`). `wasi 0.11.1+wasi-snapshot-preview1`
  / `wasip2 1.0.4+wasi-0.2.12` are build-metadata suffixes, not
  prereleases. Both prereleases are checksum-pinned like
  everything else; noted because prerelease lines get no
  semver-compatibility promise upstream.
- Build-time code surface: 47 locked crates ship a `build.rs`
  and 7 declare native `links` (`btls-sys`/boringssl,
  `clang-sys`, `libsqlite3-sys`, `ring`, `sqlite-wasm-rs`,
  `wasm-bindgen-shared`, `zstd-sys`) — all checksum-pinned via
  the lockfile; no additional pinning mechanism exists or is
  needed beyond `--locked`.
- Duplicate major versions: 23 crate names resolve to 2–3
  versions each, all semver-major splits (0.x counted by
  minor), none same-major duplicates:
  `alloc-no-stdlib 2.0.4/3.0.0`, `alloc-stdlib 0.2.4/0.3.0`,
  `base64 0.22.1/0.23.1`, `block-buffer 0.10.4/0.12.2`,
  `brotli 8.0.4/9.1.5`, `brotli-decompressor 5.0.3/6.4.2`,
  `cipher 0.4.4/0.5.2`, `const-oid 0.9.6/0.10.3`,
  `cpufeatures 0.2.17/0.3.1`, `crypto-common 0.1.7/0.2.2`,
  `digest 0.10.7/0.11.3`, `getrandom 0.2.17/0.3.4/0.4.4`,
  `hashbrown 0.16.1/0.17.2`, `hmac 0.12.1/0.13.0`,
  `inout 0.1.4/0.2.6`, `r-efi 5.3.0/7.2.0`, `rand 0.9.5/0.10.4`,
  `rand_core 0.6.4/0.9.5/0.10.1`, `sha1 0.10.7/0.11.0`,
  `sha2 0.10.9/0.11.3`, `shlex 1.3.0/2.0.1`,
  `syn 2.0.119/3.0.10`, `windows-sys 0.52.0/0.61.2`.
  Causes are upstream ecosystem splits, not manifest sloppiness:
  the RustCrypto `digest 0.10` vs `0.11` generations (pulls
  block-buffer/cipher/const-oid/cpufeatures/crypto-common/
  hmac/inout/sha1/sha2), `brotli 8` (via `wreq-util 0.2.1`) vs
  `brotli 9` (via `compression-codecs`), proc-macro `syn 2`
  stragglers vs `syn 3`, and `windows-sys 0.52` (via `ring`)
  vs `0.61`. Six duplicates involve a direct dependency on the
  older line while a transitive parent takes the newer:
  `base64` (direct `0.22`, `bcrypt`/`hyper-util` take 0.23),
  `getrandom` (`crates/cli` declares `0.3`; auth/core/
  providers/server declare `0.4`; 0.2 via `ring`/`rand_core
  0.6`), `hmac` (direct `0.12`, `rsa`/`rfc6979` take 0.13),
  `rand` (direct `0.9`, `quinn-proto` takes 0.10),
  `sha1` (`crates/gateway` `0.10` vs `crates/auth`/`rsa`
  `0.11`), `sha2` (direct `0.10`, `p521`/`rsa` take 0.11).
  Dedup opportunities, **not taken here** (each needs code
  changes or a deliberate migration, and none is a security
  issue): align `crates/cli` getrandom `0.3→0.4` (its
  `getrandom::fill` call site looks compatible, but 0.3.4
  would remain via `rand_core 0.9`, so the duplicate count
  would not drop); move gateway `sha1 0.10→0.11` with the
  digest-0.11 generation; `base64 0.22→0.23` / `hmac
  0.12→0.13` / `rand 0.9→0.10` direct bumps.

### Web pin audit (read-only; no web files touched)

- Single lockfile: `web/pnpm-lock.yaml`, `lockfileVersion:
  '9.0'`, tracked in git; no `package-lock.json`/`yarn.lock`/
  bun lock anywhere in the repo. `web/package.json` pins the
  package manager itself (`packageManager: pnpm@10.33.2`,
  `engines.node >=22.23.4`), and `Dockerfile` +
  `docs/build-and-release.md` install with
  `pnpm install --frozen-lockfile`.
- 659 package versions / 625 names / 661 snapshots (peer
  variants). **Every one of the 659 `packages:` entries has a
  `resolution.integrity` that is a well-formed `sha512-…`
  decoding to 64 bytes (0 missing, 0 malformed), and integrity
  is the only resolution key** — no `tarball:` URLs, no
  git/file/link/workspace specifiers, no `http://` anywhere in
  the lockfile (the 4 `file:` substring hits are
  `proper-lockfile`/`vfile`/`excludeLinksFromLockfile`).
  Snapshot keys and package keys correspond exactly (0 orphans
  either way, peer suffixes aside).
- Importers match `package.json` exactly: all 38 direct
  dependencies (29 dependencies + 1 optional + 8 dev) with
  identical specifiers; 36 caret ranges, 2 exact pins
  (`react 19.2.7`, `react-dom 19.2.7`), 0 wildcards/`latest`/
  non-registry specifiers. The 18 `pnpm.overrides` in
  `package.json` are identical to the lockfile `overrides:`
  section.
- `web/.npmrc` restricts install-script execution:
  `onlyBuiltDependencies=better-sqlite3,esbuild,sharp`.
- Duplicates: 30 names at 2–3 versions (e.g. `undici
  7.30.5/8.14.1`, `marked 14.0.0/18.0.3`, `zustand
  4.5.7/5.0.13`, `react-is 16.13.1/19.2.7`, `commander
  2.20.3/4.1.1/11.1.0`, `postcss 8.5.26/8.5.35`) — normal
  transitive-major spread for a build toolchain, all
  integrity-pinned. One entry carries a `deprecated:` notice:
  `prebuild-install 7.1.3` ("No longer maintained"), pulled
  only by the optional `better-sqlite3 12.10.0`. Three
  prerelease versions are locked: `@emnapi/core
  2.0.0-beta.3`, `@emnapi/runtime 2.0.0-beta.3`,
  `get-tsconfig 5.0.0-beta.7` (all transitive).

### Fixes applied

None. No yanked crate, no advisory, and no pinning defect was
found in either lockfile, so no `Cargo.lock`/`Cargo.toml` (or
web) change is justified this round; the 23 available
compatible Rust updates and the duplicate-major dedups above
are recorded as deliberate-refresh candidates, not applied
blind. Files changed: this section only.

### Verification

- Sparse-index sweep: 301/301 index files fetched, 326/326
  locked versions present, 0 yanked, 326/326 checksums match.
- `cargo audit --no-fetch --deny yanked --json`: exit 0,
  0 vulnerabilities, `warnings: {}`; synthetic yanked control
  (`serde 1.0.229`) exit 1 denied, crates.io API control
  confirms `yanked: true`.
- `cargo audit --deny yanked --json` (fetch): exit 0,
  0 vulnerabilities, DB `9af89d8dc` 2026-12-11, with the 325
  yanked-check timeouts noted above.
- `cargo update --dry-run`: exit 0, 23 compatible updates
  listed, lockfile untouched (dry run).
- `cargo metadata --locked --offline`: exit 0, 340 packages /
  14 workspace members / 340 resolve nodes.
- Manifest/lockfile/web audits by scripted parse (tomllib +
  YAML): counts and lists above; `git diff` scoped to
  `Cargo.lock`, `Cargo.toml`, and `crates/` is empty — this
  worker changed only this doc.

### Round 32 compatible-update refresh (2026-12-14)

The 23 compatible Rust updates noted above were applied as a
deliberate refresh (patch/minor only, no majors, no git/patch
deps), together with compatible web updates in
`web/package.json`/`web/pnpm-lock.yaml` (e.g. express 5.2.1→5.3.0,
jose 6.1.3→6.3.1, marked 18.0.1→18.4.1, recharts 3.7.0→3.11.3,
zustand 5.0.10→5.1.0, better-sqlite3 12.6.2→12.11.1).

One Rust update was **held back**: `hyper-util 0.1.21→0.1.22`
changes partial-HTTP/2-preface handling so
`serve::tests::dribbled_http2_preface_is_cut` fails (connection
now gets a response instead of being silently cut by the
first-request deadline; verified by stashing the lockfile —
test passes on the old lock, fails with 0.1.22, passes again
after `cargo update -p hyper-util --precise 0.1.21`). Revisit
deliberately if the new preface behavior is wanted.

Verification after refresh: `cargo audit --no-fetch --deny
yanked` exit 0 (340 crates, 0 vulnerabilities); workspace tests
2032 passed / 0 failed / 7 ignored (after the hyper-util hold);
web tests 73/73, build 249 pages; E2E 169/169 skip-build with
browser (170 with build check); live mock 21/21 direct + relay.

Round 33 added no new packages: the `/v1/models` gzip variant
made `flate2` a direct dependency of the server crate, but it
was already in the workspace tree via `openproxy-providers`,
so `Cargo.lock` still resolves 340 packages. Rounds 34–39
added no new packages either (the only lockfile change was
the same `flate2` direct-dependency edge in round 34;
`web/pnpm-lock.yaml` untouched since the round-32 refresh),
and no audit re-run is recorded for rounds 33–39: the
round-32 refresh + audit above (0 vulnerabilities /
0 warnings, `hyper-util` 0.1.22 held) is the latest recorded
audit, not a round-39 re-verification. Re-run
`cargo audit` / the web advisory check at tag time.

## Round 41 — dependency audit re-run — 2026-12-14 (at `08b023a`)

Fresh re-run of both ecosystems; supersedes the round-32 note
above that no audit re-run was recorded for rounds 33–39.
**No lockfile, manifest, or code changes** — nothing found
required one, and the SBOM was not regenerated (deps unchanged:
340 cargo packages + 659 web package versions = 999 components).

### Rust: 0 vulnerabilities, 0 warnings, 0 yanked (fresh DB)

- `cargo audit --deny yanked` (cargo-audit 0.23.0, fetch mode):
  the advisory-DB fetch **did advance** this time — from
  `9af89d8dc` (2026-12-11, 1641 advisories) to `2aa72f01d`
  (2026-12-14 12:51 +0100, "Assigned RUSTSEC-2026-0673 to
  slack-morphism, RUSTSEC-2026-0674 to uu_split"), loading
  **1643 advisories**. Exit 0, 340 crate dependencies scanned,
  0 vulnerabilities. As in round 31, fetch mode emitted
  repeated `couldn't check if the package is yanked: registry:
  request could not be completed in the allotted timeframe`
  errors, so its exit code alone does not prove yanked-clean.
- `cargo audit --no-fetch --deny yanked --json` against that
  freshly fetched DB: exit 0, `vulnerabilities.count: 0`,
  `warnings: {}` (no yanked/unmaintained/unsound/notice),
  `advisory-count: 1643`, `dependency-count: 340`.
- Yanked, live sparse-index sweep (round-31 method 1, re-run):
  301/301 unique external crate names fetched from
  `index.crates.io`, **326/326 locked versions present,
  0 yanked, 0 missing, 326/326 index `cksum` values equal the
  `Cargo.lock` checksums**. Control still detects yanking:
  index shows `serde 1.0.229` as `yanked: true`.
- Outdated: `cargo update --dry-run --verbose` exit 0 (lockfile
  untouched). **6 packages** have compatible updates:
  `autocfg 1.5.1→1.5.2`, `hyper-util 0.1.21→0.1.22` (**held**,
  round-32 HTTP/2-preface behavior change — do not upgrade),
  `rsqlite-vfs 0.1.1→0.2.0`, `sqlite-wasm-rs 0.5.5→0.6.3`
  (0.x minor jumps), `tzdb 0.7.3→0.7.4`,
  `tzdb_data 0.2.6→0.2.7`, plus removal of `hashbrown 0.16.1`.
  14 more are behind latest on incompatible lines (aes, aes-gcm,
  base64, generic-array, getrandom, hmac, matchit, md-5,
  num-bigint, rand, reqwest, rusqlite, sha1, sha2). **None
  applied**: no advisory or yanked version forces any of them;
  the patch-level ones (autocfg/tzdb/tzdb_data) are candidates
  for the next deliberate refresh, bundled with a decision on
  the two 0.x minor jumps and the hyper-util hold.

### Web: 0 advisories (live bulk endpoint)

- `npx --yes pnpm@10.33.2 audit` (the `packageManager` pin):
  still policy-blocked in this sandbox — registry responds 403
  `POST /-/npm/v1/security/audits/quick not permitted by
  policy` (fallback `/audits` also 403), exit 1. Unchanged
  from the original audit; not a finding about the deps.
- Same substitute as before, live: every name/version parsed
  from `web/pnpm-lock.yaml`'s `packages:` section
  (**659 package versions, 630 names**) POSTed to
  `https://registry.npmjs.org/-/npm/v1/security/advisories/bulk`
  — HTTP 200, **0 advisories** across all severities. Control
  query proves the endpoint detects known-bad versions:
  `dompurify 3.2.7` → 23 advisories, `lodash 4.17.20` → 4
  (neither version is in the lockfile).
- Outdated: `pnpm outdated --format json` exit 1 (outdated
  exist, normal). 15 direct dependencies are behind `latest`
  (node-forge, @types/react, @types/react-dom, react,
  react-dom, react-is, @xyflow/react, better-sqlite3, lowdb,
  ora, tailwindcss, typescript, undici, confbox,
  material-symbols) but **0 have a compatible (`wanted`)
  update** — `wanted == current` for all 15, so every one
  needs a specifier/major decision, not a lockfile refresh.
  None applied.

### Files changed

This section only. `Cargo.lock`, `web/pnpm-lock.yaml`, and all
manifests untouched (`git status` scoped to them is clean);
SBOM not regenerated because dependencies did not change.

## Round 55 — audit/SBOM freshness re-run — 2026-12-15 (at `d184800`)

Fresh re-run after round 54 removed 18 unused web dependencies
(incl. `better-sqlite3`). **No lockfile, manifest, or code
changes** — nothing found required one; `hyper-util` stays held
at 0.1.21 (round-32 HTTP/2-preface behavior change).

### Rust: 0 vulnerabilities, 0 warnings, 0 yanked (fresh DB)

- `cargo audit --deny yanked` (cargo-audit 0.23.0, fetch mode):
  the advisory DB advanced from `2aa72f01d` (2026-12-14,
  1643 advisories) to `08315c0b0` (2026-12-15 17:46 +0100,
  "Assigned RUSTSEC-2026-0682 to fips204"), loading **1651
  advisories**. Exit 0. As before, fetch mode emitted repeated
  `couldn't check if the package is yanked: registry: request
  could not be completed in the allotted timeframe` errors, so
  its exit code alone does not prove yanked-clean.
- `cargo audit --no-fetch --deny yanked --json` against that
  freshly fetched DB: exit 0, `vulnerabilities.count: 0`,
  `warnings: {}` (no yanked/unmaintained/unsound/notice),
  `advisory-count: 1651`, `dependency-count: 340`.
- Yanked, live sparse-index sweep (round-31/41 method, re-run):
  301/301 unique external crate names fetched from
  `index.crates.io`, **326/326 locked versions present,
  0 yanked, 0 missing, 326/326 index `cksum` values equal the
  `Cargo.lock` checksums**. Control still detects yanking:
  index shows `serde 1.0.229` as `yanked: true`.

### Web: 0 advisories (OSV substitute; npm endpoints policy-blocked)

- `npx --yes pnpm@10.33.2 audit` (the `packageManager` pin):
  still policy-blocked in this sandbox — registry responds 403
  `POST /-/npm/v1/security/audits/quick not permitted by
  policy` (fallback `/audits` also 403), exit 1.
- The round-41 bulk substitute is now blocked too:
  `POST https://registry.npmjs.org/-/npm/v1/security/advisories/bulk`
  returns the same policy 403 (it returned HTTP 200 in
  round 41). Sandbox policy change, not a finding about the
  deps.
- Substitute used instead: every name/version parsed from
  `web/pnpm-lock.yaml`'s `packages:` section (**422 package
  versions, 404 names**, down from 659/630 after the round-54
  pruning; `better-sqlite3` no longer present) queried via
  OSV `POST https://api.osv.dev/v1/querybatch` (ecosystem
  `npm`, batches of 200) — HTTP 200, **0 advisories** across
  all 422 versions. Control query proves detection:
  `dompurify 3.2.7` → 23 advisories, `lodash 4.17.20` → 4
  (same counts the npm bulk endpoint gave in round 41;
  neither version is in the lockfile). OSV is not the npm
  registry advisory feed, so re-run `pnpm audit` in an
  unblocked environment at tag time.

### SBOM regenerated (not committed)

`dist/sbom.cdx.json` is gitignored, so the SBOM was regenerated
to scratch only: `node scripts/generate-sbom.mjs --out
/tmp/sbom-r55.cdx.json` — validation ok, **762 components**
(cargo 340 incl. 14 workspace, npm 422), **1640 dependency
edges**, 621,321 bytes, licenses enriched cargo 340/340 and
npm 343/422 (79 `NOASSERTION` uninstalled platform variants).
Before (round-30 artifact still in `dist/`): 999 components,
2024 edges — the drop is the round-54 web pruning (npm
659 → 422); cargo side unchanged at 340. Root component now
depends on 14 workspace crates + 20 direct web dependencies.
Note: the first `--check` run enriched only cargo 14/340
because `cargo metadata --locked --offline` failed on an
uncached platform crate (`android_system_properties 0.1.7`);
`cargo fetch --locked` restored the local registry cache and
enrichment returned to 340/340. No repo files affected.

### Files changed

This section only. `Cargo.lock`, `web/pnpm-lock.yaml`, and all
manifests untouched; the regenerated SBOM went to `/tmp`
because `dist/` output is gitignored by design.
