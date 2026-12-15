# REMAINING — Việc còn lại của OpenProxy

> Trạng thái: công việc đã **resume ngày 2026-12-15** theo yêu cầu của chủ dự án
> (làm đến khi xong goals, commit/push thường xuyên, spawn subagent song song).
> Vòng 51 hoàn tất 2026-12-15; vòng 52 tiếp nối (i18n call/word -> 0,
> core 2895; cap upstream body reads; cursor pending cap; run_capture
> drain pipe; metric 501 = 19 textual). Vòng 53 (2026-12-15): cap SSE
> line-buffer 32 MiB mọi translator + unbounded reads còn lại; sửa SAML
> cert serial DER non-minimal (flake vòng 52, bug sản phẩm ~1/512 cert);
> security sweep SSRF/redirect (grok/fal/veo download pinned, cookie
> scope), traversal Windows drive/ADS, qoder multipart header injection;
> xoá dead barrel cli-tools; docs sync số vòng 52.
> **Vòng 54 hoàn tất (2026-12-15)**: dedup embedded JSON trùng
> 144.040 B khỏi binary; perf-guard sửa seeding để `/v1/models`
> thật sự hit cache (baseline p50 48,36 -> 0,83 ms, wire gzip
> 15.225 B, thêm wire-bytes guard); audit DoD cuối (bảng bằng
> chứng, kết luận: parity local xong, còn lại owner/live/
> Windows/tag + 4 cleanup local đã xử lý ngay trong vòng:
> gỡ 18 web dep không dùng gồm better-sqlite3 N-API, sửa
> astro site placeholder + mô tả package, đồng bộ số vòng 53,
> scope lại claim `not wired`); verify tuần tự: cargo test
> **2103/0/8**, fmt/clippy sạch, web **178/178**, Astro 249
> trang, E2E **185/185** skip-build, live mock **21/21**
> direct + relay, perf-guard **8/8**, install **452/452**
> sh+bash, check-docs-routes OK.
> **Vòng 55 hoàn tất (2026-12-15, optional polish)**: i18n
> tier chưa quét (single-word/generic-call/nested/frontmatter)
> đã audit + guard mở rộng + promote 22 chuỗi, core **2917**,
> mọi baseline 0; audit/SBOM chạy lại tươi (Rust 0/0/0, DB
> 1651 advisory; web 0 advisory qua OSV trên 422 version;
> SBOM 762 component/1640 edge); perf-guard chạy lại 8/8,
> baseline không drift nên không regen; sửa 6 NUL byte literal
> trong `aws_sigv4.rs` thành escape `\0` (giá trị runtime
> không đổi, +1 test); verify tuần tự: cargo test
> **2104/0/8**, fmt/clippy sạch, web **179/179**, Astro 249
> trang, E2E **185/185** skip-build, live mock **21/21**
> direct + relay, perf-guard **8/8**, install **452/452**
> sh+bash, check-docs-routes OK. **Không còn việc local
> implement được nào được biết — còn lại chỉ là quyết định
> owner / live credential / Windows-macOS runtime / tag.**
> Số vòng-50 bên dưới là bản ghi lịch sử.

## Bối cảnh ngắn

- Mục tiêu: rebuild toàn bộ backend 9Router (JS) bằng Rust thành sản phẩm
  OpenProxy hoàn chỉnh, crates trong `crates/` phục vụ UI trong `web/`, nối
  end-to-end, không JS fallback im lặng, bản cuối không phụ thuộc Node/N-API.
- Repo dev duy nhất: `quangdang46/openproxy` (đã migrate từ
  `openproxy-rust-next` ngày 2026-12-13, các repo local cũ đã xoá).
- Quy tắc làm việc đã thống nhất:
  - Push thường xuyên lên `main` sau mỗi vòng đã verify, không chờ nhắc.
  - Spawn coordinator + subagent song song theo batch khi tiếp tục.
  - **Bỏ qua CI/CD** (không tốn vòng cho `.github/workflows`, không báo trạng
    thái CI trừ khi được hỏi lại).
  - Không tự tag release, không dùng credential thật trừ khi chủ dự án cung
    cấp/cho phép. Credential gửi qua chat **không được lưu** vào file/memory.
  - Không bịa route/feature không có ở bản gốc 9Router.
  - Báo cáo thẳng bằng số liệu thật; không gọi là "GOAL-complete" hay
    "production-ready" khi còn gap bên dưới.

## Trạng thái đã đạt (vòng 50, commit `ee5b26c`, đã verify đầy đủ)

- Parity code với 9Router ở phần implement được local: **238 route / 358 method
  handler**, method gap 0; chat dispatch **129/129 provider**; catalog
  **171/173** (qwen, topaz nằm trong allowlist có chủ đích — xem mục gap);
  không còn route nào trả stub `not wired` generic (chuỗi lỗi
  `not wired without an injected transport` còn ở các seam nội bộ khi
  gọi không qua transport đã inject — hành vi đúng, không phải stub);
  TODO/FIXME/UNKNOWN = 0;
  precise-501 còn **15 site** (oracle-faithful hoặc phụ thuộc môi trường);
  vòng 52 mở rộng metric thêm **4 site raw-501** (số `501` trần ngoài
  spelling `StatusCode::NOT_IMPLEMENTED`: cursor MITM oracle-faithful,
  precise-media fallback defensive, ChatGPT Turnstile
  capability/môi trường, local-device TTS môi trường) = **19 textual
  site**, guard pin riêng 15 + 4 trong `scripts/check-docs-routes.mjs`.
- Verify vòng 50: `cargo test` **2072 passed / 0 failed / 8 ignored**;
  clippy `-D warnings` sạch; web test **162/162**; Astro build **249 trang**;
  E2E **185/185** skip-build (186 gồm build check); live mock **21/21** cả
  direct lẫn relay; perf-guard **8/8**; install harness **452/452** cả `sh`
  lẫn `bash`; `check-docs-routes` OK.
- i18n (vòng 50): core **2839 key × 34 locale**, mọi tier baseline cũ
  (JSX/ternary/Astro/attr-branch/branch/template/concat/imperative/static)
  đều về 0; position tier còn pin **39**.
- i18n (tree hiện tại, vòng 55): core **2917 key × 34 locale**
  (`CORE_KEY_FLOOR` 2917); mọi residual tier (JSX-text, ternary, Astro
  text/residual, attr-branch, branch, concat, template, imperative, static,
  position, word, call, className, nested, frontmatter) đều baseline **0**.
- Verify vòng 53 (2026-12-15): `cargo test` **2100 passed / 0 failed /
  8 ignored**; fmt + clippy `-D warnings` sạch; web test **178/178**; Astro
  build **249 trang**; E2E **185/185** skip-build (186 gồm build check);
  live mock **21/21** direct + relay; perf-guard **8/8**; install
  harness **452/452** `sh` + `bash`; `check-docs-routes` OK (238 route /
  358 handler, catalog 171/173, dispatch 129/129, 501 = 15 precise +
  4 raw = 19 textual). (Vòng 52: 2083 test, còn lại như trên.)
- Bảo mật/dependency: cargo audit **0 vuln / 0 warning / 0 yanked** (chạy lại
  tươi vòng 55, 2026-12-15, DB 1651 advisory, yanked sweep 326/326), web
  **0 advisory** qua OSV trên 422 package version (npm audit bị policy chặn
  trong sandbox — chạy lại `pnpm audit` khi tag); chrono đã gỡ hoàn toàn;
  SBOM **762 component / 1640 edge** (`scripts/generate-sbom.mjs`, vòng 55;
  giảm từ 999 do vòng 54 gỡ 18 web dep).
- Binary release ~**38,5 MB** (36,75 MiB, đo vòng 41; vòng 54 dedup embedded
  JSON −144.040 B, chưa đo lại size binary), startup ~34 ms, RSS idle ~17 MB.
- Live thật đã chứng minh **một** provider OpenAI-compatible (21/21 ngày
  2026-12-13, qua relay local vì sandbox chặn egress trực tiếp — direct Rust
  TLS egress trong sandbox chưa được chứng minh, đây là giới hạn sandbox,
  không phải kết luận về sản phẩm).
- `install.sh` thật (SHA-256 verify) đã test bằng fake-release; chưa có bằng
  chứng live vì chưa tag. Release notes `docs/releases/v0.3.0.md` là draft,
  **chưa có tag nào**; checklist ở `docs/releases/rc-checklist.md`.

## Việc đang làm (resume 2026-12-15)

1. **Vòng 51 xong 2026-12-15**: WIP `876034d` audit đúng (position 39 -> 0,
   core 2839 -> 2878, tier word/call/className pin 2/16/0), Astro guard
   mở rộng (expression children, script sinks, style/input), cap giải nén
   upstream 32 MiB chống zip-bomb, docs đồng bộ, verify tuần tự xanh hết.
   Việc tiếp theo gợi ý từ audit vòng 51: promote call 16 + word 2;
   cap upstream body reads (91 site `.bytes()/.text()`); cap cursor pending
   buffer; drain stdout/stderr trong `run_capture` tránh deadlock pipe;
   mở rộng metric 501 — **đã làm vòng 52** (15 precise + 4 raw = 19
   textual, xem mục trạng thái ở trên).
2. Vòng 52 đã promote nốt call **16** + word **2** (mọi residual tier về 0,
   core 2895); phần còn được document là chưa quét: lowercase/ALL-CAPS
   single-word return/arrow token, single-word generic call args, prose lồng
   trong array/object argument của generic call, plain variable, và
   `.astro` frontmatter ngoài các tier của `check-astro-text`; console.*
   (~142 chuỗi) cố ý không gate vì là log dev. Bản dịch hiện là
   machine-authored, chưa native review.
3. **Vòng 54 hoàn tất (2026-12-15)**: dedup embedded JSON
   144.040 B; perf-baseline regen với cache thật sự engaged
   (`/v1/models` p50 0,83 ms / p95 1,31 ms / 15.225 B gzip;
   lưu ý baseline đo bằng release binary build 2026-12-14,
   perf-path source không đổi từ đó — nên chạy lại
   `--update-baseline` sau commit trên host yên để provenance
   đúng tree); audit DoD cuối kết luận không còn gap parity
   implement được local, 4 cleanup local từ audit đã làm
   (gỡ 18 web dep thừa, astro site/description, docs số
   vòng 53, claim `not wired`); verify 2103/0/8, web 178/178,
   E2E 185/185, live mock 21/21 x2, perf 8/8, install 452/452.
   Việc local còn lại chỉ là optional: i18n tier chưa quét
   (single-word/generic-call/frontmatter), audit/SBOM/perf
   freshness, NUL bytes trong `aws_sigv4.rs`; 391 pub parity
   surface giữ nguyên theo quyết định owner.
   **Vòng 55 (2026-12-15) đã làm hết các mục optional đó**
   (xem đầu file): i18n core 2917 mọi baseline 0, audit/SBOM
   tươi 0/0/0 + 762 component, perf baseline không drift,
   NUL `aws_sigv4.rs` đã sửa; verify 2104/0/8, web 179/179,
   E2E 185/185, live mock 21/21 x2, perf 8/8, install
   452/452. Sau vòng 55 không còn việc local implement được
   nào được biết — còn lại owner/live/Windows/tag (mục dưới).
   Các mục gợi ý vòng 51 (promote call/word, cap body reads,
   cap cursor pending, drain `run_capture`, metric 501) đã xong
   vòng 52; vòng 53 xong cap SSE line-buffer, SAML serial DER,
   SSRF/traversal/header hardening, xoá dead barrel cli-tools.

## Quyết định chờ chủ dự án (trả lời một lần là đủ)

1. **Tag `v0.3.0`** trên `quangdang46/openproxy` ngay hay chưa. Tag sẽ kích
   hoạt release workflow lần đầu chạy thật, mở khoá bằng chứng live cho
   `install.sh` và URL skill. Khi tag: rebuild + dry-run + verify release thật
   theo `docs/releases/rc-checklist.md`. Không tự tag khi chưa có lệnh rõ.
2. **PR-review clause**: waiver cho các vòng đi thẳng vào `main`, hay chuyển
   sang PR flow từ nay.
3. **Live-test mở rộng**: chọn provider/IdP/MITM/tunnel/DOM/headroom nào test
   tiếp, kèm credential do chủ dự án cung cấp (dùng `tests/e2e/live.mjs`).
4. **Brand contrast**: coral `#CC785C` (trắng trên coral 3,28:1, không đạt AA
   chữ nhỏ) đổi sang `#A9583E` (5,06:1) hay giữ nguyên.
5. **WAL NORMAL vs FULL**: khuyến nghị giữ NORMAL (nhanh hơn ~70–85× đo trên
   VM này; mất điện có thể mất các transaction gần nhất, DB không corrupt).
6. **CSP enforcing flip**: hiện vẫn report-only (phase 1 + phase-2 hash);
   quyết thứ tự flip sau soak, gồm quyết định cho headroom (confinement CSP
   đang enforcing có thể chặn CDN subresource của dashboard thật — chưa verify
   live).
7. **Native review / asset thật**: 34 logo initials mark và bản dịch i18n
   (2917 key) cần người bản xứ duyệt / đầu tư asset thật.
8. **hyper-util 0.1.22**: chấp nhận thay đổi xử lý HTTP/2 preface dở dang, hay
   giữ pin 0.1.21 (test `dribbled_http2_preface_is_cut` fail trên 0.1.22).
9. **`license = "MIT"`** cho 14 workspace crate (license audit khuyến nghị).
10. **Fat LTO / codegen-units=1**: đo trên máy rảnh nếu muốn (thin LTO đã đo
    và bị loại: gzip +0,07%).
11. **GitHub token**: cần cung cấp lại mỗi khi push nếu môi trường không còn
    credential (không lưu token ở đâu cả).

## Gap / blocker còn lại (không được tuyên bố hoàn thành 100%)

- Live verification ngoài một provider đã test: provider khác, Xiaomi MiMo,
  OIDC/SAML IdP thật, headed login gặp Cloudflare/Google SSO/Turnstile, MITM
  cert-trust/hosts cần quyền, PXPIPE/tunnel cài đặt mạng thật, kiro/grok live,
  pattern fetch của headroom dashboard — đều cần credential/quyền thật.
- DOM provider (gemini-web, muse-web, chatgpt-web) cần Chromium + cookie đăng
  nhập thật lúc runtime; browsermcp dùng profile Chromium riêng, không phải
  tab Chrome đang chạy của người dùng như extension gốc.
- Windows runtime chưa test trên máy thật (chỉ cross-clippy/link sạch;
  `host_offset` dùng kernel32 FFI thay chrono).
- Catalog 171/173: qwen (upstream deprecated) và topaz (media, không có
  config) nằm allowlist — implement thêm sẽ là bịa, không tuyên bố 173/173.
- CI xanh chưa từng đạt từ vòng 10 trở đi (Actions bị chặn ở mức account,
  chưa xác nhận nguyên nhân) — và theo chỉ thị hiện tại thì bỏ qua CI/CD.
- Astro head copy (meta/title) vẫn tiếng Anh ở runtime kể cả khi đã promote key.

## Cách verify (tuần tự)

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --locked --offline -D warnings
cargo test --workspace --locked --offline
cd web && pnpm test && pnpm build   # test gồm các check i18n/icon
node tests/e2e/run.mjs --skip-build # cần playwright-core + chromium qua env, xem tests/e2e/README.md
node tests/e2e/live.mjs             # mock mặc định; live cần env credential
node scripts/perf-guard.mjs
sh tests/install.test.sh && bash tests/install.test.sh
node scripts/check-docs-routes.mjs
```

Log tiến độ từng vòng nằm ngoài repo ở `~/workspace/openproxy-work/`
(`PROGRESS-2026-12-14-roundNN.md` cho các vòng gần nhất) nếu môi trường còn giữ.
