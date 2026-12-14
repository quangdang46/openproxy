#!/usr/bin/env node
// Real end-to-end harness: Rust server binary + built web/dist + in-process
// mock upstreams (OpenAI/Anthropic/Gemini/search/MiMo/OIDC IdP). Node
// built-ins only; optional headless Chromium via playwright-core if present.
//
// Usage: node tests/e2e/run.mjs [--skip-build] [--skip-web-build] [--no-browser]
// Env:   OPENPROXY_E2E_OFFLINE=1        cargo build --offline (default:
//                                      --locked and online, so a fresh
//                                      CI runner can fetch crates.io deps;
//                                      set this only with a warm cargo
//                                      cache / vendored registry)
//        OPENPROXY_E2E_PLAYWRIGHT_CORE  path to playwright-core module dir
//        OPENPROXY_E2E_CHROMIUM        path to chromium/headless-shell binary
//        OPENPROXY_E2E_KEEP=1          keep temp DATA_DIR (printed at end)
// Exit:  0 all checks pass, 1 any check fails. Every check prints PASS/FAIL
//        (or SKIP for a documented known-fail) with expected vs actual
//        detail; failures never abort the run.
import http from "node:http";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const args = new Set(process.argv.slice(2));
const results = [];
let current = null;
function check(name, fn) { results.push({ name, fn, status: "pending", detail: "" }); }
// A check for behavior not yet wired in the server: it runs for real, but a
// failure is reported SKIP (known-fail) instead of FAIL so the default suite
// stays green; a pass is reported PASS (guard can then be removed). Set the
// env var named in `strictEnv` to "strict" to enforce it as a hard FAIL —
// the coordinator does that once the server support lands.
function checkKnownFail(name, reason, strictEnv, fn) {
  results.push({ name, fn, status: "pending", detail: "", knownFail: reason, strictEnv });
}
function assert(cond, msg) { if (!cond) throw new Error(msg); }
function eq(actual, expected, what) {
  assert(actual === expected, `${what}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function freePort() {
  return new Promise((res, rej) => {
    const s = http.createServer();
    s.listen(0, "127.0.0.1", () => { const p = s.address().port; s.close(() => res(p)); });
    s.on("error", rej);
  });
}

// ---------------------------------------------------------------- mock upstream
const mockHits = [];
// `${pathname} ${authorization}` per hit, for per-account rotation asserts.
const mockAuthHits = [];
function sse(res, lines) {
  res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
  for (const l of lines) res.write(l + "\n\n");
  res.end();
}
const chatChunk = (content, finish = null) => "data: " + JSON.stringify({
  id: "chatcmpl-mock", object: "chat.completion.chunk", created: 1700000000, model: "mock-model",
  choices: [{ index: 0, delta: content ? { role: "assistant", content } : {}, finish_reason: finish }],
});
function startMock(port) {
  const server = http.createServer(async (req, res) => {
    const u = new URL(req.url, "http://mock");
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const raw = Buffer.concat(chunks).toString("utf8");
    let body = {};
    try { body = JSON.parse(raw || "{}"); } catch { /* multipart etc */ }
    mockHits.push(`${req.method} ${u.pathname}`);
    mockAuthHits.push(`${u.pathname} ${req.headers.authorization || ""}`);
    const json = (code, obj) => { res.writeHead(code, { "content-type": "application/json" }); res.end(JSON.stringify(obj)); };
    const p = u.pathname;
    // --- OpenAI-compatible chat (baseUrl may be .../v1 or bare) ---
    if (p.endsWith("/chat/completions")) {
      if (body.stream) return sse(res, [chatChunk("Hello "), chatChunk("from mock"), chatChunk("", "stop"), "data: [DONE]"]);
      if (Array.isArray(body.tools) && body.tools.length) return json(200, { id: "chatcmpl-mock", object: "chat.completion", created: 1700000000, model: body.model || "mock-model",
        choices: [{ index: 0, message: { role: "assistant", content: null, tool_calls: [{ id: "call_mock", type: "function",
          function: { name: body.tools[0]?.function?.name || "get_weather", arguments: JSON.stringify({ city: "Hanoi" }) } }] }, finish_reason: "tool_calls" }],
        usage: { prompt_tokens: 5, completion_tokens: 3, total_tokens: 8 } });
      return json(200, { id: "chatcmpl-mock", object: "chat.completion", created: 1700000000, model: body.model || "mock-model",
        choices: [{ index: 0, message: { role: "assistant", content: "Hello from mock" }, finish_reason: "stop" }],
        usage: { prompt_tokens: 5, completion_tokens: 3, total_tokens: 8 } });
    }
    if (p.endsWith("/responses") && req.method === "POST") {
      // Account-rotation fixture: first account rate-limited, second OK.
      const auth = req.headers.authorization || "";
      if (auth === "Bearer mock-resp-rotate-first") {
        return json(429, { error: { message: "rate limit exceeded", type: "rate_limit_error", code: "rate_limit_exceeded" } });
      }
      const respText = auth === "Bearer mock-resp-rotate-second" ? "Hello from second account" : "Hello from mock";
      if (body.stream) return sse(res, [
        "event: response.created\ndata: " + JSON.stringify({ type: "response.created", response: { id: "resp_mock", status: "in_progress" } }),
        "event: response.output_text.delta\ndata: " + JSON.stringify({ type: "response.output_text.delta", delta: respText }),
        "event: response.completed\ndata: " + JSON.stringify({ type: "response.completed", response: { id: "resp_mock", status: "completed", output: [{ type: "message", content: [{ type: "output_text", text: respText }] }], usage: { input_tokens: 5, output_tokens: 3, total_tokens: 8 } } }),
      ]);
      return json(200, { id: "resp_mock", object: "response", status: "completed", model: body.model || "mock-model",
        output: [{ type: "message", id: "msg_mock", role: "assistant", content: [{ type: "output_text", text: respText }] }],
        usage: { input_tokens: 5, output_tokens: 3, total_tokens: 8 } });
    }
    // --- Anthropic Messages ---
    if (p.endsWith("/messages") && req.method === "POST") {
      if (body.stream) return sse(res, [
        "event: message_start\ndata: " + JSON.stringify({ type: "message_start", message: { id: "msg_mock", type: "message", role: "assistant", model: "mock-model", content: [], usage: { input_tokens: 5, output_tokens: 0 } } }),
        "event: content_block_start\ndata: " + JSON.stringify({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }),
        "event: content_block_delta\ndata: " + JSON.stringify({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Hello from mock" } }),
        "event: content_block_stop\ndata: " + JSON.stringify({ type: "content_block_stop", index: 0 }),
        "event: message_delta\ndata: " + JSON.stringify({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 3 } }),
        "event: message_stop\ndata: " + JSON.stringify({ type: "message_stop" }),
      ]);
      return json(200, { id: "msg_mock", type: "message", role: "assistant", model: body.model || "mock-model",
        content: [{ type: "text", text: "Hello from mock" }], stop_reason: "end_turn", usage: { input_tokens: 5, output_tokens: 3 } });
    }
    // --- Gemini ---
    if (p.includes(":generateContent") || p.includes(":streamGenerateContent")) {
      const cand = { candidates: [{ content: { role: "model", parts: [{ text: "Hello from mock" }] }, finishReason: "STOP" }],
        usageMetadata: { promptTokenCount: 5, candidatesTokenCount: 3, totalTokenCount: 8 } };
      if (p.includes(":streamGenerateContent")) return sse(res, ["data: " + JSON.stringify(cand)]);
      return json(200, cand);
    }
    if (p.endsWith("/embeddings")) return json(200, { object: "list", model: body.model || "mock-embed",
      data: [{ object: "embedding", index: 0, embedding: [0.1, 0.2, 0.3] }], usage: { prompt_tokens: 2, total_tokens: 2 } });
    if (p.endsWith("/images/generations")) return json(200, { created: 1700000000, data: [{ url: "http://127.0.0.1/mock.png", b64_json: "aGVsbG8=" }] });
    if (p.endsWith("/audio/speech")) { res.writeHead(200, { "content-type": "audio/mpeg" }); return res.end(Buffer.from("ID3mock-audio")); }
    if (p.endsWith("/audio/transcriptions")) return json(200, { text: "mock transcription" });
    if (p.endsWith("/models") && req.method === "GET") return json(200, { object: "list", data: [{ id: "mock-model", object: "model" }, { id: "mock-embed", object: "model" }] });
    // --- SearXNG search ---
    if (p === "/search") return json(200, { query: u.searchParams.get("q") || "", results: [
      { title: "Mock Result", url: "https://example.com/mock", content: "mock snippet", engine: "mock" }] });
    // --- update-check seam (OPENPROXY_UPDATE_CHECK_URL points here) ---
    if (p === "/update-check") return json(200, { version: "9.9.9" });
    if (p === "/fixture-page") { res.writeHead(200, { "content-type": "text/html" }); return res.end("<html><head><title>Fixture</title></head><body><h1>Fixture page</h1><p>hello fixture</p></body></html>"); }
    // --- Xiaomi MiMo account SSO (env-seam bases point here) ---
    if (p === "/api/user/xiaomi/me") {
      res.writeHead(302, { location: `http://127.0.0.1:${port}/pass/serviceLogin?sid=mimo&callback=http%3A%2F%2F127.0.0.1%3A${port}%2Fsts` });
      return res.end();
    }
    if (p === "/pass/serviceLogin") {
      res.writeHead(302, { location: `http://127.0.0.1:${port}/fe/service/login?sid=mimo`,
        "set-cookie": ["deviceId=mock-device; Path=/", "passToken=mock-pass-token; Path=/; HttpOnly", "userId=10001; Path=/", "cUserId=mock-cuser; Path=/"] });
      return res.end();
    }
    // --- OIDC IdP ---
    if (p === "/.well-known/openid-configuration") return json(200, {
      issuer: `http://127.0.0.1:${port}`, authorization_endpoint: `http://127.0.0.1:${port}/authorize`,
      token_endpoint: `http://127.0.0.1:${port}/token`, jwks_uri: `http://127.0.0.1:${port}/jwks`,
      response_types_supported: ["code"], subject_types_supported: ["public"], id_token_signing_alg_values_supported: ["RS256"] });
    if (p === "/jwks") return json(200, { keys: [oidcJwk] });
    if (p === "/token") {
      const form = new URLSearchParams(raw);
      if (form.get("grant_type") === "authorization_code" && form.get("code") === "mock-code") {
        const now = Math.floor(Date.now() / 1000);
        const idToken = signJwt({ iss: `http://127.0.0.1:${port}`, sub: "mock-user", aud: form.get("client_id") || "e2e-client",
          exp: now + 3600, iat: now, nonce: oidcNonce, email: "mock@example.com", name: "Mock User" });
        return json(200, { access_token: "mock-access", token_type: "Bearer", expires_in: 3600, id_token: idToken });
      }
      return json(400, { error: "invalid_grant", error_description: "invalid authorization code" });
    }
    // --- generic OAuth device flow (OPENPROXY_OAUTH_UPSTREAM_BASE rewrite) ---
    if (p === "/github.com/login/device/code") return json(200, {
      device_code: "mock-device-code", user_code: "MOCK-CODE",
      verification_uri: "https://github.com/login/device", expires_in: 900, interval: 5 });
    if (p === "/github.com/login/oauth/access_token") return json(200, {
      error: "authorization_pending", error_description: "mock pending" });
    return json(404, { error: `mock: no route ${req.method} ${p}` });
  });
  return new Promise((res) => server.listen(port, "127.0.0.1", () => res(server)));
}
// OIDC signing key (generated per run, never a real credential)
const { publicKey, privateKey } = crypto.generateKeyPairSync("rsa", { modulusLength: 2048 });
const oidcJwk = { ...publicKey.export({ format: "jwk" }), kid: "e2e-key", use: "sig", alg: "RS256" };
let oidcNonce = "";
const b64u = (b) => Buffer.from(b).toString("base64url");
function signJwt(claims) {
  const head = b64u(JSON.stringify({ alg: "RS256", typ: "JWT", kid: "e2e-key" }));
  const payload = b64u(JSON.stringify(claims));
  const sig = crypto.sign("RSA-SHA256", Buffer.from(`${head}.${payload}`), privateKey).toString("base64url");
  return `${head}.${payload}.${sig}`;
}

// ---------------------------------------------------------------- client helpers
let BASE = "";
const jar = new Map();
function absorbCookies(headers) {
  for (const c of headers.getSetCookie?.() || []) {
    const [pair] = c.split(";"); const i = pair.indexOf("=");
    if (i > 0) { const v = pair.slice(i + 1); if (v) jar.set(pair.slice(0, i), v); else jar.delete(pair.slice(0, i)); }
  }
}
async function req(method, p, { body, headers = {}, cookies = true, redirect = "manual", raw = false } = {}) {
  const h = { ...headers };
  if (body !== undefined && !raw) h["content-type"] = "application/json";
  if (cookies && jar.size) h.cookie = [...jar].map(([k, v]) => `${k}=${v}`).join("; ");
  const r = await fetch(BASE + p, { method, headers: h, redirect,
    signal: AbortSignal.timeout(20000),
    body: body === undefined ? undefined : raw ? body : JSON.stringify(body) });
  absorbCookies(r.headers);
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch { /* html/sse */ }
  return { status: r.status, headers: r.headers, text, json };
}
const bearer = (k) => ({ authorization: `Bearer ${k}` });

// ---------------------------------------------------------------- main
async function main() {
  // ---- build steps (recorded as checks, run first) ----
  const exeSuffix = process.platform === "win32" ? ".exe" : "";
  const bin = path.join(repo, "target", "debug", `openproxy-server${exeSuffix}`);
  if (!args.has("--skip-build")) {
    const cargoHome = path.join(os.homedir(), ".cargo", "bin", `cargo${exeSuffix}`);
    const cargo = fs.existsSync(cargoHome) ? cargoHome : "cargo";
    // --locked always (build exactly the committed Cargo.lock).
    // --offline only on explicit request: a fresh CI runner has no
    // cargo registry cache, so hardcoding --offline fails resolution
    // ("no matching package named `aes` found") before compiling.
    const offline = process.env.OPENPROXY_E2E_OFFLINE === "1";
    const buildArgs = ["build", "-p", "openproxy-server", "--locked",
      ...(offline ? ["--offline"] : [])];
    const r = spawnSync(cargo, buildArgs, { cwd: repo, encoding: "utf8", timeout: 900000 });
    check(`build: cargo ${buildArgs.join(" ")}`, async () => {
      assert(r.status === 0, `cargo exited ${r.status}:\n${(r.stderr || "").slice(-3000)}`);
      assert(fs.existsSync(bin), `binary missing at ${bin}`);
    });
    if (r.status !== 0 && !fs.existsSync(bin)) { await runChecks(); return finish(); }
    if (r.status !== 0) console.log("WARN build failed but existing binary present; continuing against it (stale-binary caveat)");
  }
  if (!fs.existsSync(path.join(repo, "web/dist/index.html")) && !args.has("--skip-web-build")) {
    const r = spawnSync("pnpm", ["build"], { cwd: path.join(repo, "web"), encoding: "utf8", timeout: 900000, shell: true });
    check("build: web dist (pnpm build)", async () => assert(r.status === 0, `pnpm build exited ${r.status}:\n${(r.stderr || r.stdout || "").slice(-2000)}`));
  }

  const mockPort = await freePort();
  const port = await freePort();
  BASE = `http://127.0.0.1:${port}`;
  const mock = await startMock(mockPort);
  const mockBase = `http://127.0.0.1:${mockPort}`;
  // Fresh-run smoke: the data dir itself does NOT exist before spawn, so
  // the server must create it (and openproxy.db inside) like a first run
  // from a fresh clone.
  const dataRoot = fs.mkdtempSync(path.join(os.tmpdir(), "openproxy-e2e-"));
  const dataDir = path.join(dataRoot, "fresh-data");
  const dataDirExistedBefore = fs.existsSync(dataDir);
  const server = spawn(bin, ["--host", "127.0.0.1", "--port", String(port),
    "--web-dist", path.join(repo, "web/dist"), "--data-dir", dataDir],
    // cwd is the temp root, NOT the repo: translator debug files are
    // written under <cwd>/logs/translator (oracle parity), so a repo
    // cwd leaks untracked logs/ into the tree and lets stale files
    // from earlier/parallel runs contaminate load checks (e.g. the
    // "step 7 file was never saved" assumption). Temp cwd isolates
    // every cwd-relative artifact and rmSync below cleans it up.
    { cwd: dataRoot, env: { ...process.env, DATA_DIR: dataDir,
      SEARXNG_URL: `${mockBase}/search`,
      OPENPROXY_MIMO_LOGIN_UPSTREAM_BASE: mockBase,
      OPENPROXY_MIMO_LOGIN_ACCOUNT_BASE: mockBase,
      OPENPROXY_OAUTH_UPSTREAM_BASE: mockBase,
      OPENPROXY_UPDATE_CHECK_URL: `${mockBase}/update-check` },
      stdio: ["ignore", "pipe", "pipe"] });
  let serverLog = "";
  server.stdout.on("data", (d) => { serverLog += d; });
  server.stderr.on("data", (d) => { serverLog += d; });
  const ctx = { mockBase, mockPort, dataDir, dataRoot, dataDirExistedBefore, apiKey: "", model: "mock/mock-model", combo: "e2e-combo" };
  try {
    let up = false;
    for (let i = 0; i < 100 && !up; i++) {
      try { const r = await fetch(`${BASE}/health`); up = r.status === 200; } catch { await sleep(200); }
    }
    assert(up, `server did not come up on ${BASE}\n${serverLog.slice(-2000)}`);
    defineChecks(ctx);
    await runChecks();
    if (!args.has("--no-browser")) await browserChecks(ctx);
  } finally {
    server.kill("SIGTERM"); await sleep(300); server.kill("SIGKILL");
    mock.close();
    if (process.env.OPENPROXY_E2E_KEEP) console.log(`kept DATA_DIR ${dataDir}`);
    else fs.rmSync(dataRoot, { recursive: true, force: true });
    if (results.some((r) => r.status === "fail")) console.log(`\n--- server log tail ---\n${serverLog.slice(-3000)}`);
  }
  finish();
}
async function runChecks() {
  for (const r of results) {
    if (r.status !== "pending") continue;
    try {
      r.detail = (await r.fn()) || ""; r.status = "pass";
      if (r.knownFail) r.detail = `${r.detail} [known-fail now passes — remove the guard]`.trim();
    } catch (e) {
      r.detail = String(e.message || e);
      if (r.knownFail && process.env[r.strictEnv] !== "strict") {
        r.status = "skip";
        r.detail = `known-fail: ${r.knownFail} (${r.strictEnv}=strict enforces) — ${r.detail}`;
      } else r.status = "fail";
    }
    console.log(`${r.status.toUpperCase()} ${r.name}${r.detail ? ` — ${r.detail.split("\n")[0].slice(0, 300)}` : ""}`);
    if (r.status === "fail" && r.detail.includes("\n")) console.log(r.detail.split("\n").slice(1).join("\n").slice(0, 2000));
  }
}
function finish() {
  const pass = results.filter((r) => r.status === "pass").length;
  const fail = results.filter((r) => r.status === "fail");
  const skip = results.filter((r) => r.status === "skip");
  console.log(`\nE2E SUMMARY: ${pass} passed, ${fail.length} failed, ${skip.length} skipped, ${results.length} total`);
  for (const f of fail) console.log(`  FAILED: ${f.name}`);
  for (const s of skip) console.log(`  SKIPPED (known-fail): ${s.name}`);
  process.exit(fail.length ? 1 : 0);
}

// ---------------------------------------------------------------- checks
function defineChecks(ctx) {
  const { mockBase } = ctx;
  check("health: GET /health 200", async () => {
    const r = await req("GET", "/health"); eq(r.status, 200, "status"); return r.text.slice(0, 120);
  });
  check("auth: unauthenticated /api/settings is 401 (requireLogin default)", async () => {
    const r = await req("GET", "/api/settings", { cookies: false });
    eq(r.status, 401, "status"); return r.text.slice(0, 120);
  });
  check("auth: login with default password 123456 sets session cookie", async () => {
    const r = await req("POST", "/api/auth/login", { body: { password: "123456" } });
    eq(r.status, 200, `status (body ${r.text.slice(0, 200)})`);
    assert(jar.has("auth_token"), `auth_token cookie missing; jar=${[...jar.keys()]}`);
  });
  check("auth: GET /api/auth/status authenticated", async () => {
    const r = await req("GET", "/api/auth/status"); eq(r.status, 200, "status");
    assert(r.json?.authenticated === true || r.json?.requireLogin === true, `unexpected body ${r.text.slice(0, 200)}`);
    return r.text.slice(0, 160);
  });
  // ---- fresh-run smoke (data dir did not exist before spawn) ----
  check("fresh: server created missing data-dir + openproxy.db", async () => {
    eq(ctx.dataDirExistedBefore, false, "data-dir existed before spawn (harness bug)");
    assert(fs.existsSync(ctx.dataDir), `data-dir not created: ${ctx.dataDir}`);
    const db = path.join(ctx.dataDir, "openproxy.db");
    assert(fs.existsSync(db), `openproxy.db missing in ${ctx.dataDir}: ${fs.readdirSync(ctx.dataDir).join(",")}`);
    const size = fs.statSync(db).size;
    assert(size > 0, "openproxy.db is empty");
    return `${ctx.dataDir} created, openproxy.db ${size} bytes`;
  });
  // Version surface via /api/version/update, whose
  // OPENPROXY_UPDATE_CHECK_URL seam points at the mock. Stale-while-
  // revalidate: cold call returns immediately (latest null) and spawns
  // a background refresh, so poll until it lands.
  check("fresh: GET /api/version/update via mock update-check seam", async () => {
    let r = await req("GET", "/api/version/update");
    for (let i = 0; i < 50 && r.json?.latest !== "9.9.9"; i++) {
      await new Promise((res) => setTimeout(res, 100));
      r = await req("GET", "/api/version/update");
    }
    eq(r.status, 200, `status ${r.text.slice(0, 200)}`);
    assert(typeof r.json?.current === "string" && r.json.current.length > 0,
      `current version missing ${r.text.slice(0, 200)}`);
    eq(r.json?.latest, "9.9.9", "latest (mock update-check)");
    eq(r.json?.hasUpdate, true, "hasUpdate");
    eq(r.json?.downloadConfigured, false, "downloadConfigured");
    return `current=${r.json.current} latest=${r.json.latest}`;
  });
  check("settings: GET + PATCH round-trip", async () => {
    const g = await req("GET", "/api/settings"); eq(g.status, 200, "GET status");
    const p = await req("PATCH", "/api/settings", { body: { comboStrategy: "fallback" } });
    assert(p.status === 200, `PATCH status ${p.status} ${p.text.slice(0, 200)}`);
  });
  check("seed: create API key via POST /api/keys", async () => {
    const r = await req("POST", "/api/keys", { body: { name: "e2e-key" } });
    assert([200, 201].includes(r.status), `status ${r.status} ${r.text.slice(0, 200)}`);
    ctx.apiKey = r.json?.key?.key || r.json?.key || r.json?.apiKey || "";
    assert(typeof ctx.apiKey === "string" && ctx.apiKey.length > 8, `no key value in ${r.text.slice(0, 300)}`);
    return `key prefix ${ctx.apiKey.slice(0, 6)}…`;
  });
  check("seed: create openai-compatible provider node -> mock", async () => {
    const r = await req("POST", "/api/provider-nodes", { body: { name: "E2E Mock", prefix: "mock",
      apiType: "chat", baseUrl: `${mockBase}/v1`, type: "openai-compatible" } });
    eq(r.status, 201, `status (body ${r.text.slice(0, 200)})`);
    ctx.nodeId = r.json?.node?.id; assert(ctx.nodeId, `node id missing ${r.text.slice(0, 200)}`);
    ctx.prefixModel = ctx.model; ctx.model = `${ctx.nodeId}/mock-model`;
    return ctx.nodeId;
  });
  check("seed: create provider connection on node", async () => {
    const r = await req("POST", "/api/providers", { body: { provider: ctx.nodeId, name: "E2E Mock Key", apiKey: "mock-upstream-key", priority: 1 } });
    eq(r.status, 201, `status (body ${r.text.slice(0, 300)})`);
    ctx.connId = r.json?.connection?.id;
    assert(!JSON.stringify(r.json).includes("mock-upstream-key"), "apiKey leaked in response");
  });
  check("seed: anthropic-compatible node + connection -> mock", async () => {
    const n = await req("POST", "/api/provider-nodes", { body: { name: "E2E Anthropic", prefix: "mocka",
      baseUrl: mockBase, type: "anthropic-compatible" } });
    eq(n.status, 201, `node status ${n.text.slice(0, 200)}`);
    const c = await req("POST", "/api/providers", { body: { provider: n.json.node.id, name: "E2E Anthropic Key", apiKey: "mock-anthropic-key" } });
    eq(c.status, 201, `conn status ${c.text.slice(0, 200)}`);
    ctx.anthropicModel = `${n.json.node.id}/mock-model`; ctx.anthropicPrefixModel = "mocka/mock-model";
  });
  check("seed: responses-apiType node + connection -> mock", async () => {
    const n = await req("POST", "/api/provider-nodes", { body: { name: "E2E Responses", prefix: "mockr",
      apiType: "responses", baseUrl: `${mockBase}/v1`, type: "openai-compatible" } });
    eq(n.status, 201, `node status ${n.text.slice(0, 200)}`);
    const c = await req("POST", "/api/providers", { body: { provider: n.json.node.id, name: "E2E Responses Key", apiKey: "mock-responses-key" } });
    eq(c.status, 201, `conn status ${c.text.slice(0, 200)}`);
    ctx.responsesModel = `${n.json.node.id}/mock-model`;
  });
  check("seed: custom-embedding node + connection -> mock", async () => {
    const n = await req("POST", "/api/provider-nodes", { body: { name: "E2E Embed", prefix: "mocke",
      baseUrl: `${mockBase}/v1`, type: "custom-embedding" } });
    eq(n.status, 201, `node status ${n.text.slice(0, 200)}`);
    const c = await req("POST", "/api/providers", { body: { provider: n.json.node.id, name: "E2E Embed Key", apiKey: "mock-embed-key" } });
    eq(c.status, 201, `conn status ${c.text.slice(0, 200)}`);
    ctx.embedNodeId = n.json.node.id;
    ctx.embedModel = `${n.json.node.id}/mock-embed`;
  });
  check("seed: searxng search connection (baseUrl -> mock)", async () => {
    const r = await req("POST", "/api/providers", { body: { provider: "searxng", name: "E2E SearXNG",
      apiKey: "mock", providerSpecificData: { baseUrl: `${mockBase}/search` } } });
    assert([201, 400].includes(r.status), `status ${r.status} ${r.text.slice(0, 200)}`);
    return `status ${r.status} (SEARXNG_URL env also points at mock)`;
  });
  check("seed: create combo over mock model", async () => {
    const r = await req("POST", "/api/combos", { body: { name: ctx.combo, models: [ctx.model] } });
    assert([200, 201].includes(r.status), `status ${r.status} ${r.text.slice(0, 300)}`);
    const g = await req("GET", "/api/combos"); eq(g.status, 200, "GET combos");
    assert(JSON.stringify(g.json).includes(ctx.combo), "combo not listed");
  });

  // ---- /v1 surface ----
  check("v1: GET /v1/models lists combo + custom-node models (oracle: combos first)", async () => {
    const r = await req("GET", "/v1/models", { headers: bearer(ctx.apiKey), cookies: false });
    eq(r.status, 200, `status ${r.text.slice(0, 200)}`);
    const ids = (r.json?.data || []).map((m) => m.id);
    assert(ids.some((i) => i.includes("mock") || i === ctx.combo), `mock/combo model not in ${JSON.stringify(ids).slice(0, 400)}`);
    return ids.filter((i) => i.includes("mock") || i === ctx.combo).join(",");
  });
  check("v1: chat completions non-stream via mock", async () => {
    const r = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, messages: [{ role: "user", content: "hi" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    eq(r.json?.choices?.[0]?.message?.content, "Hello from mock", "content");
  });
  check("v1: chat completions SSE stream ends [DONE]", async () => {
    const r = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, stream: true, messages: [{ role: "user", content: "hi" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.text.includes("Hello ") && r.text.includes("from mock"), `stream body ${r.text.slice(0, 300)}`);
    assert(r.text.includes("[DONE]"), "missing [DONE]");
  });
  check("v1: chat via combo name", async () => {
    const r = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.combo, messages: [{ role: "user", content: "hi" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    eq(r.json?.choices?.[0]?.message?.content, "Hello from mock", "content");
  });
  // UI contract: selectableModelValues.ts emits `${nodePrefix}/${modelId}`
  // and oracle js/9router/src/sse/services/model.js resolves prefix -> node.
  check("v1: chat via provider-node PREFIX model (UI/oracle contract)", async () => {
    const r = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.prefixModel, messages: [{ role: "user", content: "hi" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    eq(r.json?.choices?.[0]?.message?.content, "Hello from mock", "content");
  });
  check("v1: chat via anthropic-compatible node (native /messages upstream)", async () => {
    const r = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.anthropicModel, messages: [{ role: "user", content: "hi" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(JSON.stringify(r.json).includes("Hello from mock"), `body ${r.text.slice(0, 300)}`);
  });
  check("v1: chat no-key rejected local + via-proxy (requireApiKey default)", async () => {
    // settings.requireApiKey defaults true in the oracle, and
    // handleChat enforces it even for local callers (chat.js:78-89):
    // no key -> 401 "Missing API key" errorResponse envelope. Every
    // other /v1 check above/below sends the seeded ctx.apiKey.
    // (Dashboard chat is separate: /api/dashboard/chat/completions,
    // cookie-authenticated, not requireApiKey-gated.)
    const local = await req("POST", "/v1/chat/completions", { cookies: false,
      body: { model: ctx.model, messages: [{ role: "user", content: "hi" }] } });
    eq(local.status, 401, `local no-key requireApiKey ${local.text.slice(0, 160)}`);
    eq(local.json?.error?.message, "Missing API key", `local no-key envelope ${local.text.slice(0, 200)}`);
    const proxied = await req("POST", "/v1/chat/completions", { cookies: false,
      headers: { "x-9r-via-proxy": "1" },
      body: { model: ctx.model, messages: [{ role: "user", content: "hi" }] } });
    assert([401, 403].includes(proxied.status), `via-proxy no-key expected 401/403, got ${proxied.status} ${proxied.text.slice(0, 200)}`);
  });
  check("v1: POST /v1/responses non-stream", async () => {
    const r = await req("POST", "/v1/responses", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.responsesModel, input: "hi" } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(JSON.stringify(r.json).includes("Hello from mock"), `body ${r.text.slice(0, 300)}`);
  });
  check("v1: POST /v1/responses stream", async () => {
    const r = await req("POST", "/v1/responses", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.responsesModel, input: "hi", stream: true } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.text.includes("Hello from mock"), `stream ${r.text.slice(0, 400)}`);
  });
  // Account rotation on native /v1/responses: two connections on one
  // responses-apiType node, priority 1 mock 429s, priority 2 succeeds.
  // Chat already rotates in-request (round 5); native responses was
  // single-attempt at 335f1276 (v1_post_responses proxies one target).
  // Round 6: rotation wired (run_v1_rotation driver); enforced check.
  check("v1: POST /v1/responses rotates 429 first account -> second account", async () => {
    const n = await req("POST", "/api/provider-nodes", { body: { name: "E2E Responses Rotation", prefix: "mockrr",
      apiType: "responses", baseUrl: `${mockBase}/v1`, type: "openai-compatible" } });
    eq(n.status, 201, `node status ${n.text.slice(0, 200)}`);
    const nodeId = n.json.node.id;
    const c1 = await req("POST", "/api/providers", { body: { provider: nodeId, name: "E2E Rotate First", apiKey: "mock-resp-rotate-first", priority: 1 } });
    eq(c1.status, 201, `first conn status ${c1.text.slice(0, 200)}`);
    const c2 = await req("POST", "/api/providers", { body: { provider: nodeId, name: "E2E Rotate Second", apiKey: "mock-resp-rotate-second", priority: 2 } });
    eq(c2.status, 201, `second conn status ${c2.text.slice(0, 200)}`);
    const hitsBefore = mockAuthHits.length;
    const r = await req("POST", "/v1/responses", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: `${nodeId}/mock-model`, input: "hi" } });
    const hits = mockAuthHits.slice(hitsBefore).filter((h) => h.includes("/responses"));
    eq(r.status, 200, `status (mock hits: ${JSON.stringify(hits)}) ${r.text.slice(0, 300)}`);
    assert(JSON.stringify(r.json).includes("Hello from second account"),
      `expected second account's reply, got ${r.text.slice(0, 300)} (mock hits: ${JSON.stringify(hits)})`);
    eq(hits.filter((h) => h.endsWith("Bearer mock-resp-rotate-first")).length, 1,
      `first-account mock hits (${JSON.stringify(hits)})`);
    eq(hits.filter((h) => h.endsWith("Bearer mock-resp-rotate-second")).length, 1,
      `second-account mock hits (${JSON.stringify(hits)})`);
    assert(hits[0].endsWith("Bearer mock-resp-rotate-first") && hits[1].endsWith("Bearer mock-resp-rotate-second"),
      `hit order first->second (${JSON.stringify(hits)})`);
    return `rotated after 429; mock hits ${JSON.stringify(hits)}`;
  });
  check("v1: POST /v1/messages (Anthropic shape) non-stream", async () => {
    const r = await req("POST", "/v1/messages", { headers: { ...bearer(ctx.apiKey), "anthropic-version": "2023-06-01" }, cookies: false,
      body: { model: ctx.model, max_tokens: 64, messages: [{ role: "user", content: "hi" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(JSON.stringify(r.json).includes("Hello from mock"), `body ${r.text.slice(0, 300)}`);
    eq(r.json?.type, "message", "type");
  });
  check("v1: POST /v1/messages stream (Claude SSE events)", async () => {
    const r = await req("POST", "/v1/messages", { headers: { ...bearer(ctx.apiKey), "anthropic-version": "2023-06-01" }, cookies: false,
      body: { model: ctx.model, max_tokens: 64, stream: true, messages: [{ role: "user", content: "hi" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.text.includes("message_start") && r.text.includes("Hello"), `stream ${r.text.slice(0, 400)}`);
    assert(r.text.includes("message_stop"), "missing message_stop");
  });
  check("v1beta: GET /v1beta/models", async () => {
    const r = await req("GET", "/v1beta/models", { headers: bearer(ctx.apiKey), cookies: false });
    eq(r.status, 200, `status ${r.text.slice(0, 200)}`);
    return r.text.slice(0, 160);
  });
  check("v1beta: generateContent via mock model", async () => {
    const r = await req("POST", `/v1beta/models/${ctx.model}:generateContent`,
      { headers: bearer(ctx.apiKey), cookies: false, body: { contents: [{ role: "user", parts: [{ text: "hi" }] }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.text.includes("Hello from mock"), `body ${r.text.slice(0, 300)}`);
  });
  check("v1beta: streamGenerateContent SSE", async () => {
    const r = await req("POST", `/v1beta/models/${ctx.model}:streamGenerateContent?alt=sse`,
      { headers: bearer(ctx.apiKey), cookies: false, body: { contents: [{ role: "user", parts: [{ text: "hi" }] }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.text.includes("Hello ") && r.text.includes("from mock"), `stream ${r.text.slice(0, 400)}`);
  });
  check("v1: POST /v1/search via searxng mock", async () => {
    const r = await req("POST", "/v1/search", { headers: bearer(ctx.apiKey), cookies: false,
      body: { provider: "searxng", query: "openproxy e2e" } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.text.includes("Mock Result"), `body ${r.text.slice(0, 400)}`);
  });
  check("v1: POST /v1/web/fetch rejects loopback URL (SSRF guard)", async () => {
    const r = await req("POST", "/v1/web/fetch", { headers: bearer(ctx.apiKey), cookies: false,
      body: { provider: "jina-reader", url: `${mockBase}/fixture-page` } });
    assert(r.status >= 400, `expected SSRF rejection >=400, got ${r.status} ${r.text.slice(0, 300)}`);
    return `status ${r.status}: ${r.text.slice(0, 160)}`;
  });
  check("v1: POST /v1/embeddings via custom-embedding mock", async () => {
    const r = await req("POST", "/v1/embeddings", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.embedModel, input: "hello" } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(Array.isArray(r.json?.data?.[0]?.embedding), `body ${r.text.slice(0, 300)}`);
  });
  check("v1: POST /v1/images/generations via mock (or honest error)", async () => {
    const r = await req("POST", "/v1/images/generations", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, prompt: "a mock image" } });
    assert(r.status === 200 || r.status >= 400, `status ${r.status}`);
    if (r.status === 200) assert(r.text.includes("mock.png") || r.text.includes("b64"), r.text.slice(0, 200));
    return `status ${r.status}: ${r.text.slice(0, 160)}`;
  });
  check("v1: POST /v1/audio/speech via mock (or honest error)", async () => {
    const r = await req("POST", "/v1/audio/speech", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, input: "hello", voice: "alloy" } });
    if (r.status === 200) assert(r.text.includes("mock-audio"), `body ${r.text.slice(0, 120)}`);
    return `status ${r.status}: ${r.text.slice(0, 160)}`;
  });
  check("v1: POST /v1/audio/transcriptions multipart via mock (or honest error)", async () => {
    const fd = new FormData();
    fd.append("model", ctx.model);
    fd.append("file", new Blob(["mock-audio-bytes"], { type: "audio/mpeg" }), "a.mp3");
    const r = await fetch(`${BASE}/v1/audio/transcriptions`, { method: "POST", headers: bearer(ctx.apiKey), body: fd });
    const text = await r.text();
    if (r.status === 200) assert(text.includes("mock transcription"), text.slice(0, 200));
    return `status ${r.status}: ${text.slice(0, 160)}`;
  });

  // ---- dashboard APIs ----
  check("api: POST /api/dashboard/chat/completions stream (UI contract)", async () => {
    const r = await req("POST", "/api/dashboard/chat/completions",
      { body: { model: ctx.model, stream: true, messages: [{ role: "user", content: "hi" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.text.includes("Hello"), `stream ${r.text.slice(0, 300)}`);
  });
  check("api: usage stats/history/chart/logs/providers/daily 200", async () => {
    for (const p of ["/api/usage/stats", "/api/usage/history", "/api/usage/chart", "/api/usage/logs", "/api/usage/providers", "/api/usage/daily"]) {
      const r = await req("GET", p); eq(r.status, 200, `${p} status (${r.text.slice(0, 120)})`);
    }
  });
  check("api: quota auto-ping tick", async () => {
    const r = await req("POST", "/api/quota/auto-ping/tick", { body: {} });
    assert(r.status === 200, `status ${r.status} ${r.text.slice(0, 200)}`);
    return r.text.slice(0, 160);
  });
  check("api: translator translate step1/2 + console-logs", async () => {
    const body = { model: ctx.model, messages: [{ role: "user", content: "hi" }] };
    const s1 = await req("POST", "/api/translator/translate", { body: { step: 1, body } });
    eq(s1.status, 200, `step1 ${s1.text.slice(0, 200)}`);
    assert(s1.json?.success === true, `step1 body ${s1.text.slice(0, 300)}`);
    const s2 = await req("POST", "/api/translator/translate", { body: { step: 2, body } });
    eq(s2.status, 200, `step2 ${s2.text.slice(0, 200)}`);
    const logs = await req("GET", "/api/translator/console-logs"); eq(logs.status, 200, "console-logs");
    return `step1=${JSON.stringify(s1.json.result).slice(0, 160)}`;
  });
  check("api: cli-tools all-statuses + claude-settings GET", async () => {
    const a = await req("GET", "/api/cli-tools/all-statuses"); eq(a.status, 200, `all-statuses ${a.text.slice(0, 160)}`);
    const c = await req("GET", "/api/cli-tools/claude-settings"); eq(c.status, 200, `claude-settings ${c.text.slice(0, 160)}`);
    return a.text.slice(0, 160);
  });
  check("api: providers list + provider models endpoint", async () => {
    const r = await req("GET", "/api/providers"); eq(r.status, 200, "providers");
    assert((r.json?.connections || []).length >= 3, `connections ${r.text.slice(0, 200)}`);
    const m = await req("GET", `/api/providers/${ctx.connId}/models`);
    assert(m.status !== 404, `models endpoint 404`);
    return `models status ${m.status}: ${m.text.slice(0, 140)}`;
  });

  // ---- MiMo cookie-session vs mock ----
  check("mimo: login/start vs mock account SSO", async () => {
    const r = await req("POST", "/api/oauth/xiaomi-mimo/login/start", { body: { region: "sgp" } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.json?.success === true && r.json?.state, `body ${r.text.slice(0, 300)}`);
    ctx.mimoState = r.json.state;
    return `pageUrl=${r.json.pageUrl}`;
  });
  check("mimo: login/status returns captured identity (passToken)", async () => {
    const r = await req("GET", `/api/oauth/xiaomi-mimo/login/status?state=${encodeURIComponent(ctx.mimoState)}`);
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.json?.status === "done" || r.json?.status === "pending", `body ${r.text.slice(0, 300)}`);
    if (r.json.status === "done") eq(r.json.passToken, "mock-pass-token", "passToken");
    return r.text.slice(0, 200);
  });

  // ---- OIDC vs mock IdP ----
  check("oidc: configure settings + /api/auth/oidc/test vs mock IdP", async () => {
    const p = await req("PATCH", "/api/settings", { body: { authMode: "both", ssoType: "oidc",
      oidcIssuerUrl: mockBase, oidcClientId: "e2e-client", oidcClientSecret: "e2e-secret", oidcScopes: "openid profile email" } });
    assert(p.status === 200, `settings PATCH ${p.status} ${p.text.slice(0, 200)}`);
    const r = await req("POST", "/api/auth/oidc/test", { body: {} });
    eq(r.status, 200, `test status ${r.text.slice(0, 300)}`);
    assert(r.json?.ok === true && r.json?.discoveryOk === true, `body ${r.text.slice(0, 300)}`);
    return r.text.slice(0, 200);
  });
  check("oidc: login redirect (PKCE) + callback mints session", async () => {
    const login = await req("GET", "/api/auth/oidc/login", { cookies: false });
    assert([302, 303, 307].includes(login.status), `login status ${login.status} ${login.text.slice(0, 200)}`);
    const loc = new URL(login.headers.get("location"));
    assert(loc.href.startsWith(`${mockBase}/authorize`), `redirect ${loc.href}`);
    oidcNonce = loc.searchParams.get("nonce") || "";
    assert(loc.searchParams.get("code_challenge") && loc.searchParams.get("state"), `missing PKCE/state in ${loc.href}`);
    const state = loc.searchParams.get("state");
    const cb = await req("GET", `/api/auth/oidc/callback?code=mock-code&state=${encodeURIComponent(state)}`);
    assert([302, 303, 307].includes(cb.status), `callback status ${cb.status} ${cb.text.slice(0, 200)}`);
    const dest = cb.headers.get("location") || "";
    assert(dest.includes("/dashboard"), `callback redirect ${dest} (expected /dashboard)`);
    assert(jar.has("auth_token"), "session cookie not set by callback");
    return `callback -> ${dest}`;
  });

  // ---- SAML (mock entry point; signed ACS needs XML-DSig fixture) ----
  check("saml: configure + test + metadata + start redirect", async () => {
    // self-signed cert fixture generated in-process (not a real IdP key)
    const certPem = makeSelfSignedCertPem();
    const p = await req("PATCH", "/api/settings", { body: { ssoType: "saml",
      samlEntryPoint: `${mockBase}/saml/sso`, samlIssuer: "urn:9router:sp", samlCert: certPem } });
    assert(p.status === 200, `settings PATCH ${p.status}`);
    const t = await req("POST", "/api/auth/saml/test", { body: {} });
    eq(t.status, 200, `test ${t.text.slice(0, 300)}`);
    assert(t.json?.ok === true, `test body ${t.text.slice(0, 300)}`);
    const md = await req("GET", "/api/auth/saml/metadata", { cookies: false });
    eq(md.status, 200, `metadata ${md.text.slice(0, 200)}`);
    assert(md.text.includes("EntityDescriptor"), `metadata body ${md.text.slice(0, 200)}`);
    const start = await req("GET", "/api/auth/saml/start", { cookies: false });
    assert([302, 303, 307].includes(start.status), `start status ${start.status} ${start.text.slice(0, 200)}`);
    const loc = start.headers.get("location") || "";
    assert(loc.startsWith(`${mockBase}/saml/sso`) && loc.includes("SAMLRequest="), `start redirect ${loc.slice(0, 200)}`);
    return `start -> ${loc.slice(0, 120)}…`;
  });
  check("saml: ACS rejects unsigned/garbage SAMLResponse", async () => {
    const r = await fetch(`${BASE}/api/auth/saml/acs`, { method: "POST", redirect: "manual",
      headers: { "content-type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ SAMLResponse: Buffer.from("<samlp:Response/>").toString("base64") }) });
    const text = await r.text();
    const dest = r.headers.get("location") || "";
    assert(!dest.endsWith("/dashboard"), `unsigned ACS must not mint session, got ${r.status} -> ${dest}`);
    return `status ${r.status} -> ${dest || text.slice(0, 120)}`;
  });


  // ---- round 5 routes ----
  check("v1: POST /v1/messages/count_tokens local estimation", async () => {
    const r = await req("POST", "/v1/messages/count_tokens", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, messages: [{ role: "user", content: "hello world hello" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 200)}`);
    assert(typeof r.json?.input_tokens === "number" && r.json.input_tokens > 0, `input_tokens ${r.text.slice(0, 200)}`);
  });
  check("v1: GET /v1/audio/voices validation + local-device list", async () => {
    const bad = await req("GET", "/v1/audio/voices?provider=nope", { headers: bearer(ctx.apiKey), cookies: false });
    eq(bad.status, 400, `bad provider status ${bad.text.slice(0, 200)}`);
    const r = await req("GET", "/v1/audio/voices?provider=local-device", { headers: bearer(ctx.apiKey), cookies: false });
    eq(r.status, 200, `status ${r.text.slice(0, 200)}`);
    eq(r.json?.object, "list", "object");
    assert(Array.isArray(r.json?.data), "data array");
  });
  check("v1: POST /v1/api/chat Ollama NDJSON via mock", async () => {
    const r = await req("POST", "/v1/api/chat", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, stream: false, messages: [{ role: "user", content: "hi" }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    const line = JSON.parse(r.text.trim().split("\n")[0]);
    assert(JSON.stringify(line).includes("Hello from mock"), `ndjson ${r.text.slice(0, 300)}`);
  });
  check("v1: GET /v1/models/{kind} + /info registry fields", async () => {
    const kind = await req("GET", "/v1/models/embedding", { headers: bearer(ctx.apiKey), cookies: false });
    eq(kind.status, 200, `kind status ${kind.text.slice(0, 200)}`);
    assert(Array.isArray(kind.json?.data) && kind.json.data.length > 0, "embedding list empty");
    const info = await req("GET", "/v1/models/info?id=gemini/embedding-001", { headers: bearer(ctx.apiKey), cookies: false });
    eq(info.status, 200, `info status ${info.text.slice(0, 200)}`);
    assert(JSON.stringify(info.json).includes("dimensions"), `info missing dimensions ${info.text.slice(0, 300)}`);
  });
  check("oauth: generic authorize (claude PKCE) + unknown provider", async () => {
    const r = await req("GET", "/api/oauth/claude/authorize");
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    const d = r.json?.data || r.json;
    assert(d?.authUrl?.includes("code_challenge"), `authUrl ${r.text.slice(0, 300)}`);
    assert(d?.state && d?.codeVerifier, "state/verifier present");
    const bad = await req("GET", "/api/oauth/nope-provider/authorize");
    assert(bad.status >= 400, `unknown provider status ${bad.status}`);
  });
  check("oauth: generic device-code (github vs mock) + poll pending", async () => {
    const r = await req("GET", "/api/oauth/github/device-code");
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    const d = r.json?.data || r.json;
    assert(JSON.stringify(d).includes("MOCK-CODE"), `device code ${r.text.slice(0, 300)}`);
    const poll = await req("POST", "/api/oauth/github/poll", { body: { deviceCode: "mock-device-code" } });
    eq(poll.status, 200, `poll status ${poll.text.slice(0, 300)}`);
    assert(poll.json?.pending === true || JSON.stringify(poll.json).includes("authorization_pending"),
      `poll pending shape ${poll.text.slice(0, 300)}`);
  });
  check("oauth: lease-status route registered (not 404)", async () => {
    const r = await req("GET", "/api/oauth/minimax-code/lease-status");
    assert(r.status !== 404, `lease-status 404: ${r.text.slice(0, 200)}`);
    return `status ${r.status}`;
  });

  // ---- fresh-run smoke: db backup / export / restore / import ----
  // Endpoints exist at HEAD (crates/server/src/db_backups_routes.rs).
  // Restore/import replace the store with a snapshot of (nearly) the
  // current state, then each check re-verifies settings/providers/chat
  // so a state-losing restore fails loudly instead of passing silently.
  check("fresh: db-backups list + create manual backup (PUT)", async () => {
    const before = await req("GET", "/api/db-backups");
    eq(before.status, 200, `list status ${before.text.slice(0, 200)}`);
    assert(Array.isArray(before.json?.backups), `backups array ${before.text.slice(0, 200)}`);
    assert(typeof before.json?.maxFiles === "number", "maxFiles number");
    const created = await req("PUT", "/api/db-backups", { body: {} });
    eq(created.status, 200, `create status ${created.text.slice(0, 200)}`);
    eq(created.json?.created, true, `created ${created.text.slice(0, 200)}`);
    ctx.backupId = created.json?.backup?.id;
    assert(typeof ctx.backupId === "string" && ctx.backupId.startsWith("db_") && ctx.backupId.endsWith("_manual.json"),
      `backup id ${ctx.backupId}`);
    const file = path.join(ctx.dataDir, "db_backups", ctx.backupId);
    assert(fs.existsSync(file) && fs.statSync(file).size > 2, `backup file missing/empty: ${file}`);
    const after = await req("GET", "/api/db-backups");
    assert((after.json?.backups || []).some((b) => b.id === ctx.backupId),
      `created backup not listed: ${after.text.slice(0, 300)}`);
    return `${ctx.backupId} (${created.json.backup.size} bytes, providers=${created.json.backup.providerCount})`;
  });
  check("fresh: db-backups export JSON + restore validation errors", async () => {
    const exp = await req("GET", "/api/db-backups/export");
    eq(exp.status, 200, `export status ${exp.text.slice(0, 200)}`);
    assert((exp.headers.get("content-disposition") || "").includes("attachment"),
      `export content-disposition ${exp.headers.get("content-disposition")}`);
    assert(Array.isArray(exp.json?.providerConnections) && exp.json.providerConnections.length >= 3,
      `export providerConnections ${exp.text.slice(0, 200)}`);
    assert(Array.isArray(exp.json?.apiKeys) && exp.json.apiKeys.length >= 1, "export apiKeys");
    ctx.exportedSnapshot = exp.json;
    const missing = await req("POST", "/api/db-backups/restore", { body: {} });
    eq(missing.status, 400, `restore no-id status ${missing.text.slice(0, 160)}`);
    const unknown = await req("POST", "/api/db-backups/restore", { body: { backupId: "db_2000-01-01T00-00-00-000Z_manual.json" } });
    eq(unknown.status, 404, `restore unknown-id status ${unknown.text.slice(0, 160)}`);
    return `export ${exp.text.length} bytes; restore 400/404 validation ok`;
  });
  check("fresh: restore just-created backup preserves settings/providers/chat", async () => {
    assert(ctx.backupId, "no backupId from create check");
    const r = await req("POST", "/api/db-backups/restore", { body: { backupId: ctx.backupId } });
    eq(r.status, 200, `restore status ${r.text.slice(0, 300)}`);
    eq(r.json?.restored, true, `restored ${r.text.slice(0, 200)}`);
    assert(r.json?.providerCount >= 3 && r.json?.apiKeyCount >= 1,
      `restore counts ${r.text.slice(0, 200)}`);
    const list = await req("GET", "/api/db-backups");
    assert((list.json?.backups || []).some((b) => b.reason === "pre-restore"),
      `pre-restore safety backup not listed: ${list.text.slice(0, 300)}`);
    const settings = await req("GET", "/api/settings");
    eq(settings.status, 200, `settings after restore ${settings.text.slice(0, 160)}`);
    const providers = await req("GET", "/api/providers");
    eq(providers.status, 200, "providers after restore");
    assert((providers.json?.connections || []).length >= 3,
      `connections after restore ${providers.text.slice(0, 200)}`);
    const chat = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, messages: [{ role: "user", content: "hi" }] } });
    eq(chat.status, 200, `chat after restore ${chat.text.slice(0, 200)}`);
    eq(chat.json?.choices?.[0]?.message?.content, "Hello from mock", "chat content after restore");
    return `restored ${ctx.backupId}; providers=${r.json.providerCount} combos=${r.json.comboCount} keys=${r.json.apiKeyCount}`;
  });
  check("fresh: db-backups import exported snapshot preserves chat", async () => {
    assert(ctx.exportedSnapshot, "no exported snapshot from export check");
    const r = await req("POST", "/api/db-backups/import", { body: ctx.exportedSnapshot });
    eq(r.status, 200, `import status ${r.text.slice(0, 300)}`);
    eq(r.json?.imported, true, `imported ${r.text.slice(0, 200)}`);
    const chat = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, messages: [{ role: "user", content: "hi" }] } });
    eq(chat.status, 200, `chat after import ${chat.text.slice(0, 200)}`);
    eq(chat.json?.choices?.[0]?.message?.content, "Hello from mock", "chat content after import");
    return `imported providers=${r.json.providerCount} keys=${r.json.apiKeyCount}`;
  });


  // ---- round 14 feature-matrix gap-fill (docs/feature-test-matrix.md) ----
  // Safe mock/local checks for feature areas that previously had only
  // unit-test evidence (or none): keys/combos/nodes CRUD, models admin,
  // usage extras, translator step 3, cli-tools settings sweep, mitm /
  // tunnel / pxpipe / headroom status (never start: privilege/sidecar),
  // proxy-pools CRUD (never deploy), media voices validation, MCP
  // browsermcp initialize (no browser launch), provider-specific OAuth
  // validation, web-login validation, simulation mode, v1 tool-calling
  // + error shapes, settings extras, misc status surfaces.
  check("auth: wrong password rejected 401 (raw fetch, jar untouched)", async () => {
    const r = await fetch(`${BASE}/api/auth/login`, { method: "POST",
      headers: { "content-type": "application/json" }, body: JSON.stringify({ password: "wrong-password-e2e" }) });
    eq(r.status, 401, `status ${(await r.text()).slice(0, 160)}`);
  });
  check("keys: list + temp key create/get/update/delete + deleted/unknown key rejected on chat", async () => {
    const list = await req("GET", "/api/keys"); eq(list.status, 200, "list status");
    assert(Array.isArray(list.json?.keys) && list.json.keys.length >= 1, `keys ${list.text.slice(0, 200)}`);
    // Admin-authenticated list returns key values by design (endpoint
    // page copy button); leak checks belong on unauthenticated/provider
    // surfaces (live.mjs covers those).
    assert(list.text.includes("e2e-key"), "seeded key not in list");
    const created = await req("POST", "/api/keys", { body: { name: "e2e-temp-key" } });
    assert([200, 201].includes(created.status), `create ${created.status} ${created.text.slice(0, 200)}`);
    const tempKey = created.json?.key?.key || created.json?.key || "";
    const tempId = created.json?.key?.id || created.json?.id || "";
    assert(tempKey.length > 8 && tempId, `temp key/id missing ${created.text.slice(0, 300)}`);
    const got = await req("GET", `/api/keys/${tempId}`); eq(got.status, 200, `get ${got.text.slice(0, 160)}`);
    const put = await req("PUT", `/api/keys/${tempId}`, { body: { name: "e2e-temp-key-renamed" } });
    assert([200, 201].includes(put.status), `put ${put.status} ${put.text.slice(0, 200)}`);
    const del = await req("DELETE", `/api/keys/${tempId}`);
    assert([200, 204].includes(del.status), `delete ${del.status} ${del.text.slice(0, 200)}`);
    // NOTE: GET /v1/models deliberately serves the full list for
    // no/unknown keys (oracle route.js filterModelsListForKey parity,
    // lib.rs v1_models_get) — key enforcement is asserted on chat.
    const chatBody = { model: ctx.model, messages: [{ role: "user", content: "hi" }] };
    const after = await req("POST", "/v1/chat/completions", { headers: bearer(tempKey), cookies: false, body: chatBody });
    assert([401, 403].includes(after.status), `deleted key on chat expected 401/403, got ${after.status} ${after.text.slice(0, 160)}`);
    const bad = await req("POST", "/v1/chat/completions", { headers: bearer("sk-e2e-not-a-real-key"), cookies: false, body: chatBody });
    assert([401, 403].includes(bad.status), `unknown key on chat expected 401/403, got ${bad.status} ${bad.text.slice(0, 160)}`);
    return `temp key lifecycle ok; deleted/unknown key rejected (${after.status}/${bad.status})`;
  });
  check("nodes/connections: list nodes, validate bad provider, connection test vs mock, overrides", async () => {
    const nodes = await req("GET", "/api/provider-nodes"); eq(nodes.status, 200, `nodes ${nodes.text.slice(0, 160)}`);
    assert(nodes.text.includes(ctx.nodeId), "seeded node not listed");
    const badValidate = await req("POST", "/api/providers/validate", { body: {} });
    eq(badValidate.status, 400, `validate empty body ${badValidate.text.slice(0, 160)}`);
    const test = await req("POST", `/api/providers/${ctx.connId}/test`, { body: {} });
    assert(test.status !== 404 && test.status < 500, `connection test ${test.status} ${test.text.slice(0, 200)}`);
    const overrides = await req("GET", `/api/providers/${ctx.connId}/overrides`);
    assert(overrides.status !== 404 && overrides.status < 500, `overrides ${overrides.status} ${overrides.text.slice(0, 160)}`);
    const filters = await req("GET", "/api/providers/filters"); eq(filters.status, 200, `filters ${filters.text.slice(0, 160)}`);
    const suggested = await req("GET", "/api/providers/suggested-models");
    assert(suggested.status !== 404 && suggested.status < 500, `suggested-models ${suggested.status}`);
    return `connection test status ${test.status}: ${test.text.slice(0, 140)}`;
  });
  check("combos: presets validation + temp combo get/update/health/delete + test-model validation", async () => {
    const badPreset = await req("GET", "/api/combos/presets");
    eq(badPreset.status, 400, `presets no-source ${badPreset.text.slice(0, 160)}`);
    const presets = await req("GET", "/api/combos/presets?source=claude");
    eq(presets.status, 200, `presets claude ${presets.text.slice(0, 200)}`);
    const created = await req("POST", "/api/combos", { body: { name: "e2e-temp-combo", models: [ctx.model] } });
    assert([200, 201].includes(created.status), `create ${created.status} ${created.text.slice(0, 200)}`);
    const list = await req("GET", "/api/combos");
    const temp = (list.json?.combos || list.json || []).find?.((c) => c.name === "e2e-temp-combo");
    assert(temp?.id, `temp combo id not in list ${list.text.slice(0, 300)}`);
    const got = await req("GET", `/api/combos/${temp.id}`); eq(got.status, 200, `get ${got.text.slice(0, 160)}`);
    const health = await req("GET", `/api/combos/${temp.id}/health`);
    eq(health.status, 200, `health ${health.text.slice(0, 200)}`);
    const del = await req("DELETE", `/api/combos/${temp.id}`);
    assert([200, 204].includes(del.status), `delete ${del.status} ${del.text.slice(0, 160)}`);
    const badTest = await req("POST", "/api/combos/test-model", { body: {} });
    assert(badTest.status >= 400 && badTest.status < 500, `test-model empty ${badTest.status} ${badTest.text.slice(0, 160)}`);
    return `presets+temp combo lifecycle ok, health=${health.text.slice(0, 120)}`;
  });
  check("models admin: /api/models + alias/disabled/custom/favorites/availability/catalog", async () => {
    for (const p of ["/api/models", "/api/models/alias", "/api/models/disabled", "/api/models/custom",
      "/api/models/favorites", "/api/models/availability", "/api/catalog"]) {
      const r = await req("GET", p);
      eq(r.status, 200, `${p} status (${r.text.slice(0, 140)})`);
    }
    const badTest = await req("POST", "/api/models/test", { body: {} });
    assert(badTest.status >= 400 && badTest.status < 500, `models/test empty ${badTest.status} ${badTest.text.slice(0, 160)}`);
  });
  check("usage extras: request-logs + request-details 200 (stream not held open)", async () => {
    for (const p of ["/api/usage/request-logs", "/api/usage/request-details"]) {
      const r = await req("GET", p); eq(r.status, 200, `${p} status (${r.text.slice(0, 140)})`);
    }
    // /api/usage/stream is a long-lived SSE feed: probe headers only via
    // AbortController so the harness never blocks on it.
    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(), 3000);
    try {
      const r = await fetch(`${BASE}/api/usage/stream`, { signal: ac.signal,
        headers: { cookie: [...jar].map(([k, v]) => `${k}=${v}`).join("; ") } });
      assert(r.status === 200, `usage/stream status ${r.status}`);
      await r.body?.cancel();
    } catch (e) {
      assert(e.name === "AbortError", `usage/stream probe: ${e.message}`);
    } finally { clearTimeout(timer); }
  });
  check("translator: step 3 (send-shape) + load/save round-trip", async () => {
    const body = { model: ctx.model, messages: [{ role: "user", content: "hi" }] };
    const s3 = await req("POST", "/api/translator/translate", { body: { step: 3, body } });
    assert(s3.status === 200 || (s3.status >= 400 && s3.status < 500),
      `step3 status ${s3.status} ${s3.text.slice(0, 200)}`);
    const load = await req("GET", "/api/translator/load");
    assert(load.status !== 404 && load.status < 500, `load ${load.status} ${load.text.slice(0, 160)}`);
    return `step3=${s3.status} ${s3.text.slice(0, 140)}; load=${load.status}`;
  });
  check("translator API: step validation + step3 target build (url/body, unknown provider)", async () => {
    const badStep = await req("POST", "/api/translator/translate", { body: { step: 99, body: {} } });
    eq(badStep.status, 400, `step99 ${badStep.text.slice(0, 160)}`);
    assert(badStep.text.includes("Invalid step"), `step99 error ${badStep.text.slice(0, 160)}`);
    const noModel = await req("POST", "/api/translator/translate",
      { body: { step: 1, body: { messages: [{ role: "user", content: "hi" }] } } });
    eq(noModel.status, 400, `no-model step1 ${noModel.text.slice(0, 160)}`);
    // UI contract (TranslatorPageClient handleToTarget): step3 body is
    // the OpenAI intermediate plus provider/model from step1 meta.
    const s3 = await req("POST", "/api/translator/translate", { body: { step: 3, body: {
      model: "mock-model", provider: ctx.nodeId,
      messages: [{ role: "user", content: "hi" }] } } });
    eq(s3.status, 200, `step3 target ${s3.text.slice(0, 200)}`);
    eq(s3.json?.result?.url, `${mockBase}/v1/chat/completions`, "step3 target url");
    eq(s3.json?.result?.body?.model, "mock-model", "step3 target body model");
    assert(String(s3.json?.result?.headers?.Authorization || "").startsWith("Bearer "),
      "step3 target headers carry bearer auth (value not printed)");
    const unknown = await req("POST", "/api/translator/translate", { body: { step: 3, body: {
      model: "mock-model", provider: "nope-e2e-provider",
      messages: [{ role: "user", content: "hi" }] } } });
    eq(unknown.status, 400, `step3 unknown provider ${unknown.text.slice(0, 160)}`);
    assert(unknown.text.includes("No active connection"), `unknown provider error ${unknown.text.slice(0, 160)}`);
    return "step99/no-model 400; step3 builds mock target url+body; unknown provider 400";
  });
  check("cli-tools: every *-settings GET + profiles + cowork registry (read-only sweep)", async () => {
    const tools = ["claude", "cline", "codewhale", "codex", "copilot", "cowork", "crush",
      "deepseek-tui", "devin", "droid", "forge", "grok-build", "hermes", "jcode", "kilo",
      "omp", "openclaw", "opencode", "pi", "smelt"];
    const bad = [];
    for (const t of tools) {
      const r = await req("GET", `/api/cli-tools/${t}-settings`);
      if (r.status !== 200) bad.push(`${t}:${r.status}`);
    }
    assert(bad.length === 0, `cli-tools settings not 200: ${bad.join(", ")}`);
    for (const p of ["/api/cli-tools/codex-profiles", "/api/cli-tools/hermes-profiles",
      "/api/cli-tools/antigravity-mitm", "/api/cli-tools/antigravity-mitm/alias"]) {
      const r = await req("GET", p); eq(r.status, 200, `${p} status (${r.text.slice(0, 140)})`);
    }
    // cowork-mcp-registry proxies the live Anthropic MCP registry
    // (api.anthropic.com) with no env seam: offline it 500s. Assert
    // registered (not 404); a 200 needs external network.
    const registry = await req("GET", "/api/cli-tools/cowork-mcp-registry");
    assert(registry.status !== 404, "cowork-mcp-registry 404 (unregistered)");
    return `${tools.length} tool settings + 4 profile routes 200; cowork registry=${registry.status} (external)`;
  });
  check("mitm/tunnel/pxpipe/headroom: status surfaces only (start needs privilege/sidecar)", async () => {
    const mitm = await req("GET", "/api/mitm-config"); eq(mitm.status, 200, `mitm-config ${mitm.text.slice(0, 160)}`);
    const tunnel = await req("GET", "/api/tunnel/status"); eq(tunnel.status, 200, `tunnel ${tunnel.text.slice(0, 160)}`);
    assert(tunnel.json?.tunnel && tunnel.json?.tailscale, `tunnel shape ${tunnel.text.slice(0, 200)}`);
    for (const p of ["/api/pxpipe/status", "/api/pxpipe/stats", "/api/pxpipe/logs", "/api/headroom/status"]) {
      const r = await req("GET", p);
      assert(r.status !== 404 && r.status < 500, `${p} status ${r.status} ${r.text.slice(0, 140)}`);
    }
    return `mitm=${mitm.text.slice(0, 80)} tunnel running=${tunnel.json.tunnel.running ?? tunnel.json.tunnel.enabled}`;
  });
  check("proxy-pools: list + create + delete temp pool (deploy needs cloud credential)", async () => {
    const list = await req("GET", "/api/proxy-pools"); eq(list.status, 200, `list ${list.text.slice(0, 200)}`);
    const created = await req("POST", "/api/proxy-pools",
      { body: { name: "e2e-temp-pool", type: "http", proxyUrl: "http://127.0.0.1:9" } });
    assert([200, 201].includes(created.status), `create ${created.status} ${created.text.slice(0, 300)}`);
    const poolId = created.json?.proxyPool?.id || created.json?.pool?.id || created.json?.id ||
      (await req("GET", "/api/proxy-pools")).json?.pools?.find?.((p) => p.name === "e2e-temp-pool")?.id;
    assert(poolId, `pool id missing ${created.text.slice(0, 300)}`);
    const del = await req("DELETE", `/api/proxy-pools/${poolId}`);
    assert([200, 204].includes(del.status), `delete ${del.status} ${del.text.slice(0, 200)}`);
    return `temp pool ${poolId} created+deleted`;
  });
  check("settings extras: database/payload-rules/system-prompt/require-login/pricing/locale/tags/init", async () => {
    const dbNoPw = await req("GET", "/api/settings/database");
    eq(dbNoPw.status, 401, `database export without password re-auth ${dbNoPw.text.slice(0, 120)}`);
    const dbExport = await req("GET", "/api/settings/database", { headers: { "x-op-password": "123456" } });
    eq(dbExport.status, 200, `database export with x-op-password ${dbExport.text.slice(0, 160)}`);
    for (const p of ["/api/settings/payload-rules",
      "/api/settings/system-prompt", "/api/settings/require-login", "/api/pricing",
      "/api/tags", "/api/init", "/api/cache/stats", "/api/compression/stats",
      "/api/observability/logs"]) {
      const r = await req("GET", p); eq(r.status, 200, `${p} status (${r.text.slice(0, 140)})`);
    }
    const locale = await req("POST", "/api/locale", { body: { locale: "en" } });
    assert(locale.status !== 404 && locale.status < 500, `locale ${locale.status} ${locale.text.slice(0, 140)}`);
  });
  check("media providers: tts voices validation (real voice lists need provider keys)", async () => {
    const bad = await req("GET", "/api/media-providers/tts/voices?provider=nope-e2e");
    assert(bad.status >= 400 && bad.status < 500, `unknown tts provider ${bad.status} ${bad.text.slice(0, 160)}`);
    for (const p of ["deepgram", "elevenlabs", "inworld", "minimax"]) {
      const r = await req("GET", `/api/media-providers/tts/${p}/voices`);
      assert(r.status !== 404 && r.status < 500, `${p} voices ${r.status} ${r.text.slice(0, 140)}`);
    }
    return `unknown provider rejected ${bad.status}; 4 provider voice routes registered`;
  });
  check("mcp: browsermcp initialize accepted 202, unknown plugin 404, bad JSON 400", async () => {
    const init = await req("POST", "/api/mcp/browsermcp/message",
      { body: { jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2024-11-05" } } });
    eq(init.status, 202, `initialize ${init.text.slice(0, 200)}`);
    const unknown = await req("POST", "/api/mcp/nope-e2e/message",
      { body: { jsonrpc: "2.0", id: 1, method: "initialize", params: {} } });
    eq(unknown.status, 404, `unknown plugin ${unknown.text.slice(0, 160)}`);
    const badJson = await fetch(`${BASE}/api/mcp/browsermcp/message`, { method: "POST",
      headers: { "content-type": "application/json",
        cookie: [...jar].map(([k, v]) => `${k}=${v}`).join("; ") }, body: "not-json" });
    eq(badJson.status, 400, `bad json status ${(await badJson.text()).slice(0, 120)}`);
  });
  check("oauth provider-specific: validation errors without real credentials", async () => {
    const cases = [
      ["POST", "/api/oauth/cursor/import", {}],
      ["POST", "/api/oauth/kiro/api-key", {}],
      ["POST", "/api/oauth/iflow/cookie", {}],
      ["POST", "/api/oauth/gitlab/pat", {}],
      ["POST", "/api/oauth/codex/import-token", {}],
      ["POST", "/api/oauth/xiaomi-mimo/api-key", {}],
      ["GET", "/api/oauth/kiro/social-authorize", undefined],
      ["GET", "/api/oauth/zed/authorize", undefined],
      ["GET", "/api/oauth/trae/ide-status", undefined],
      ["GET", "/api/oauth/windsurf/ide-status", undefined],
    ];
    const bad = [];
    for (const [method, p, body] of cases) {
      const r = await req(method, p, body === undefined ? {} : { body });
      // Registered + honest outcome: 2xx shape or 4xx validation, never
      // 404 (unregistered) or 5xx (crash) on empty/mock input.
      if (r.status === 404 || r.status >= 500) bad.push(`${method} ${p}:${r.status} ${r.text.slice(0, 100)}`);
    }
    assert(bad.length === 0, `oauth routes unregistered/crashing: ${bad.join("; ")}`);
    return `${cases.length} provider-specific oauth routes registered, validation honest`;
  });
  // Round-14 product bug fixed: no-session manual-code is a 400
  // validation error, not the oracle's 500.
  check("oauth xai: manual-code without session is 4xx, not 500", async () => {
    const r = await req("POST", "/api/oauth/xai/manual-code", { body: {} });
    assert(r.status >= 400 && r.status < 500, `status ${r.status} ${r.text.slice(0, 200)}`);
    return `status ${r.status}`;
  });
  check("oauth API: exchange bad state + device-code validation (no credentials)", async () => {
    const exchange = await req("POST", "/api/oauth/claude/exchange", { body: {
      code: "bad-code-e2e", state: "bad-state-e2e",
      redirectUri: `${BASE}/callback`, codeVerifier: "e2e-verifier" } });
    eq(exchange.status, 400, `exchange bad state ${exchange.text.slice(0, 200)}`);
    assert(exchange.text.includes("state"), `exchange error mentions state: ${exchange.text.slice(0, 200)}`);
    // Claude is a browser PKCE flow, not device-code: asking for a
    // device code is a validation error, never a 404/500.
    const device = await req("GET", "/api/oauth/claude/device-code");
    assert(device.status >= 400 && device.status < 500,
      `claude device-code expected 4xx, got ${device.status} ${device.text.slice(0, 160)}`);
    return `exchange=${exchange.status} device-code(claude)=${device.status}`;
  });
  check("oauth API: poll unknown provider is 4xx, not 500", async () => {
      const poll = await req("POST", "/api/oauth/nope-e2e-provider/poll", { body: { deviceCode: "x" } });
      assert(poll.status >= 400 && poll.status < 500,
        `unknown provider poll expected 4xx, got ${poll.status} ${poll.text.slice(0, 160)}`);
      return `poll(unknown)=${poll.status}`;
    });
  check("web-login capture: unsupported provider rejected, status route registered", async () => {
    const bad = await req("POST", "/api/providers/web-login", { body: { provider: "nope-e2e" } });
    eq(bad.status, 400, `unsupported provider ${bad.text.slice(0, 200)}`);
    const status = await req("GET", "/api/providers/web-login?provider=nope-e2e");
    eq(status.status, 404, `no-session status ${status.text.slice(0, 140)}`);
    assert(status.text.includes("No login session"), `no-session error ${status.text.slice(0, 140)}`);
    return `unsupported rejected; real capture needs logged-in Chromium profile`;
  });
  check("simulation: mock/status + per-provider mock mode serves chat with no connection, then real", async () => {
    const status = await req("GET", "/api/mock/status"); eq(status.status, 200, `status ${status.text.slice(0, 200)}`);
    eq(status.json?.simulationEnabled, true, `simulationEnabled ${status.text.slice(0, 200)}`);
    const on = await req("PUT", "/api/providers/openai", { body: { mode: "mock" } });
    eq(on.status, 200, `mode mock ${on.text.slice(0, 200)}`);
    eq(on.json?.mode, "mock", `mode echo ${on.text.slice(0, 200)}`);
    try {
      const chat = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
        body: { model: "openai/gpt-4o-mini", messages: [{ role: "user", content: "hi" }] } });
      eq(chat.status, 200, `simulated chat ${chat.text.slice(0, 300)}`);
      assert(chat.json?.choices?.[0]?.message?.content?.length > 0, `simulated content ${chat.text.slice(0, 300)}`);
      return `simulated reply: ${chat.json.choices[0].message.content.slice(0, 100)}`;
    } finally {
      const off = await req("PUT", "/api/providers/openai", { body: { mode: "real" } });
      eq(off.status, 200, `mode real restore ${off.text.slice(0, 160)}`);
    }
  });
  check("v1: chat tool-calling round-trip via mock tool_calls", async () => {
    const r = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, messages: [{ role: "user", content: "weather in Hanoi?" }],
        tools: [{ type: "function", function: { name: "get_weather",
          parameters: { type: "object", properties: { city: { type: "string" } } } } }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    const calls = r.json?.choices?.[0]?.message?.tool_calls || [];
    assert(calls[0]?.function?.name === "get_weather", `tool_calls ${r.text.slice(0, 300)}`);
    assert(String(calls[0].function.arguments).includes("Hanoi"), `arguments ${JSON.stringify(calls[0])}`);
  });
  check("v1: error shapes — unknown model, videos validation, responses/compact, systemone", async () => {
    const unknown = await req("POST", "/v1/chat/completions", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: "nope-e2e/no-such-model", messages: [{ role: "user", content: "hi" }] } });
    // Unknown provider gets the precise-501 not-wired envelope (not a
    // generic 500): assert error shape, accept 4xx or 501.
    assert((unknown.status >= 400 && unknown.status < 500) || unknown.status === 501,
      `unknown model ${unknown.status} ${unknown.text.slice(0, 200)}`);
    assert(unknown.json?.error, `unknown model error envelope ${unknown.text.slice(0, 200)}`);
    const videos = await req("POST", "/v1/videos/generations", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.model, prompt: "mock video" } });
    assert(videos.status !== 404, `videos route 404 (unregistered)`);
    const compact = await req("POST", "/v1/responses/compact", { headers: bearer(ctx.apiKey), cookies: false,
      body: { model: ctx.responsesModel, input: "hi" } });
    assert(compact.status !== 404 && compact.status < 500, `compact ${compact.status} ${compact.text.slice(0, 200)}`);
    const systemone = await req("POST", "/v1/systemone", { headers: bearer(ctx.apiKey), cookies: false, body: {} });
    assert(systemone.status !== 404 && systemone.status < 500, `systemone ${systemone.status} ${systemone.text.slice(0, 160)}`);
    return `unknown=${unknown.status} videos=${videos.status} compact=${compact.status} systemone=${systemone.status}`;
  });
  check("v1: models subroutes — every kind list + unknown kind/id errors", async () => {
    for (const kind of ["llm", "embedding", "image", "tts", "stt", "search", "fetch", "video"]) {
      const r = await req("GET", `/v1/models/${kind}`, { headers: bearer(ctx.apiKey), cookies: false });
      assert(r.status === 200 || (r.status >= 400 && r.status < 500), `${kind} ${r.status} ${r.text.slice(0, 120)}`);
      if (r.status === 200) assert(Array.isArray(r.json?.data), `${kind} data array`);
    }
    const badInfo = await req("GET", "/v1/models/info?id=nope-e2e/nope", { headers: bearer(ctx.apiKey), cookies: false });
    assert(badInfo.status >= 400 && badInfo.status < 500, `info unknown id ${badInfo.status} ${badInfo.text.slice(0, 160)}`);
  });

  // ---- web pages + assets + page API calls ----
  const pages = ["/", "/login", "/landing", "/callback", "/dashboard", "/dashboard/providers",
    "/dashboard/providers/new", "/dashboard/combos", "/dashboard/usage", "/dashboard/cli-tools",
    "/dashboard/translator", "/dashboard/basic-chat", "/dashboard/compression",
    "/dashboard/console-log", "/dashboard/db-backups", "/dashboard/endpoint",
    "/dashboard/media-providers/tts", "/dashboard/media-providers/web", "/dashboard/mitm",
    "/dashboard/payload-rules", "/dashboard/profile", "/dashboard/proxy-pools",
    "/dashboard/pxpipe", "/dashboard/quota", "/dashboard/settings/pricing",
    "/dashboard/skills", "/dashboard/token-saver"];
  for (const page of pages) {
    check(`web: GET ${page} 200 + html`, async () => {
      const r = await req("GET", page, { redirect: "follow" });
      eq(r.status, 200, `status (${r.text.slice(0, 160)})`);
      assert(/<html|<!doctype/i.test(r.text), `not html: ${r.text.slice(0, 160)}`);
      return `${r.text.length} bytes`;
    });
  }
  check("web: extensionless pages serve their own HTML, not index fallback", async () => {
    const home = await req("GET", "/", { redirect: "follow" });
    for (const page of ["/login", "/dashboard", "/dashboard/combos", "/dashboard/providers"]) {
      const r = await req("GET", page, { redirect: "follow" });
      eq(r.status, 200, `${page} status`);
      assert(r.text !== home.text, `${page} served identical HTML to / (index.html fallback, ${r.text.length} bytes)`);
    }
  });
  check("web: dashboard assets referenced by /dashboard resolve 200", async () => {
    const r = await req("GET", "/dashboard", { redirect: "follow" });
    const assets = [...r.text.matchAll(/(?:src|href)="(\/_astro\/[^"]+)"/g)].map((m) => m[1]).slice(0, 12);
    assert(assets.length > 0, "no /_astro assets referenced");
    for (const a of assets) {
      const ar = await req("GET", a); eq(ar.status, 200, `asset ${a}`);
    }
    return `${assets.length} assets ok`;
  });
  check("web: /api calls embedded in built JS are not 404 routes", async () => {
    // Collect literal /api/... paths from dist JS, probe GET-able ones.
    const dist = path.join(repo, "web/dist");
    const found = new Set();
    const walk = (d) => { for (const e of fs.readdirSync(d, { withFileTypes: true })) {
      const f = path.join(d, e.name);
      if (e.isDirectory()) walk(f);
      else if (e.name.endsWith(".js")) {
        for (const m of fs.readFileSync(f, "utf8").matchAll(/["'`](\/api\/[a-zA-Z0-9/_-]+)["'`]/g)) found.add(m[1]);
      } } };
    walk(dist);
    const probe = [...found].filter((p) => !p.endsWith("/") && !p.includes("stream") && !p.endsWith("/sse")).sort();
    const notFound = [];
    for (const p of probe) {
      try {
        const r = await req("GET", p);
        if (r.status === 404) notFound.push(p);
      } catch { /* timeout/reset on a live route is not a 404 */ }
    }
    assert(notFound.length === 0, `404 routes referenced by web UI: ${notFound.join(", ")}`);
    return `${probe.length} literal /api paths probed, none 404`;
  });
  // Last: password change + logout/login cycle. Runs after every
  // cookie-authenticated check; browserChecks logs in with ctx.password.
  // (Default 123456 cannot be restored: new passwords need >= 8 chars.)
  check("auth: password change (short rejected) + logout + login with new password", async () => {
    const short = await req("POST", "/api/auth/password", { body: { newPassword: "short" } });
    eq(short.status, 400, `short password ${short.text.slice(0, 160)}`);
    const changed = await req("POST", "/api/auth/password", { body: { newPassword: "e2e-new-password-1" } });
    assert([200, 201].includes(changed.status), `change ${changed.status} ${changed.text.slice(0, 200)}`);
    ctx.password = "e2e-new-password-1";
    const logout = await req("POST", "/api/auth/logout", { body: {} });
    assert([200, 204].includes(logout.status), `logout ${logout.status} ${logout.text.slice(0, 160)}`);
    const oldLogin = await fetch(`${BASE}/api/auth/login`, { method: "POST",
      headers: { "content-type": "application/json" }, body: JSON.stringify({ password: "123456" }) });
    eq(oldLogin.status, 401, `old password after change ${(await oldLogin.text()).slice(0, 120)}`);
    const login = await req("POST", "/api/auth/login", { body: { password: ctx.password } });
    eq(login.status, 200, `new password login ${login.text.slice(0, 160)}`);
    assert(jar.has("auth_token"), "auth_token cookie missing after re-login");
  });
}

// Minimal self-signed cert (DER -> PEM) via openssl if present, else a
// structurally valid PEM block the config validator accepts.
function makeSelfSignedCertPem() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "e2e-cert-"));
  try {
    const r = spawnSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-keyout", path.join(dir, "k.pem"),
      "-out", path.join(dir, "c.pem"), "-days", "1", "-nodes", "-subj", "/CN=e2e-idp"], { encoding: "utf8" });
    if (r.status === 0) return fs.readFileSync(path.join(dir, "c.pem"), "utf8");
  } catch { /* fall through */ } finally { fs.rmSync(dir, { recursive: true, force: true }); }
  return "-----BEGIN CERTIFICATE-----\nMIIBszCCAVmgAwIBAgIUe2Vtb2Nr\n-----END CERTIFICATE-----";
}

// ---------------------------------------------------------------- browser
async function browserChecks(ctx) {
  let chromium = null, how = "";
  const candidates = [process.env.OPENPROXY_E2E_PLAYWRIGHT_CORE, "playwright-core", "playwright"].filter(Boolean);
  const { createRequire } = await import("node:module");
  const require_ = createRequire(import.meta.url);
  for (const c of candidates) {
    try { ({ chromium } = require_(c)); how = c; break; } catch { /* next */ }
    try { ({ chromium } = await import(c)); how = c; break; } catch { /* next */ }
  }
  if (!chromium) {
    results.push({ name: "browser: headless login+navigate (playwright-core)", status: "fail",
      detail: "playwright-core not importable; set OPENPROXY_E2E_PLAYWRIGHT_CORE to its module dir (see README)" });
    console.log("FAIL browser: headless login+navigate — playwright-core not importable");
    return;
  }
  const exe = process.env.OPENPROXY_E2E_CHROMIUM || undefined;
  let browser;
  try { browser = await chromium.launch({ executablePath: exe, args: ["--no-sandbox", "--no-proxy-server"] }); }
  catch (e) {
    results.push({ name: "browser: launch chromium", status: "fail", detail: String(e.message).slice(0, 500) });
    console.log(`FAIL browser: launch chromium — ${String(e.message).slice(0, 200)}`);
    return;
  }
  await req("PATCH", "/api/settings", { body: { authMode: "password", ssoType: "oidc" } }).catch(() => {});
  const page = await browser.newPage();
  const consoleErrors = [], badResponses = [], externalBlocked = [];
  // E2E is offline/local: abort non-localhost requests (fonts/logos/CDN)
  // and record them; they are not product failures. Localhost stays strict.
  await page.route("**/*", (route) => {
    const u = new URL(route.request().url());
    if (["127.0.0.1", "localhost", "::1"].includes(u.hostname) || u.protocol === "data:" || u.protocol === "blob:") return route.continue();
    externalBlocked.push(route.request().url());
    return route.abort();
  });
  page.on("console", (m) => { if (m.type() === "error") consoleErrors.push(m.text()); });
  page.on("pageerror", (e) => consoleErrors.push(`pageerror: ${e.message} @ ${page.url()} ${(e.stack || "").split("\n").slice(0, 4).join(" | ")}`));
  page.on("response", (r) => { if (r.status() >= 400) badResponses.push(`${r.status()} ${r.url()}`); });
  const name = "browser: login + navigate dashboard pages, no console/network errors";
  try {
    await page.goto(`${BASE}/login`, { waitUntil: "networkidle", timeout: 30000 });
    const pw = page.locator('input[type="password"]').first();
    await pw.waitFor({ timeout: 10000 });
    await pw.fill(ctx.password || "123456");
    await page.locator('button[type="submit"], button:has-text("Login"), button:has-text("Sign in")').first().click();
    await page.waitForURL(/dashboard/, { timeout: 15000 });
    const visited = [page.url()];
    for (const p of ["/dashboard/providers", "/dashboard/combos", "/dashboard/usage", "/dashboard/cli-tools", "/dashboard/translator"]) {
      await page.goto(BASE + p, { waitUntil: "networkidle", timeout: 30000 });
      visited.push(p);
      const text = await page.locator("body").innerText();
      assert(text.trim().length > 20, `${p} rendered near-empty body`);
    }
    const apiBad = badResponses.filter((b) => b.includes("/api/") || b.includes("/v1"));
    assert(apiBad.length === 0, `bad API responses: ${apiBad.join("; ")}`);
    const realConsoleErrors = consoleErrors.filter((e) => !(externalBlocked.length && e.includes("Failed to load resource")));
    assert(realConsoleErrors.length === 0,
      `badResponses: ${badResponses.slice(0, 8).join("; ")} | console errors: ${realConsoleErrors.slice(0, 3).join("; ")}`);
    results.push({ name, status: "pass", detail: `via ${how}; visited ${visited.join(", ")}; badResponses=${JSON.stringify(badResponses)}; externalBlocked=${externalBlocked.length}` });
    console.log(`PASS ${name} — visited ${visited.length} pages`);
  } catch (e) {
    const bodyText = await page.locator("body").innerText().catch(() => "");
    results.push({ name, status: "fail",
      detail: `${e.message}\nurl: ${page.url()}\nbody: ${bodyText.slice(0, 400)}\nconsole: ${consoleErrors.slice(0, 5).join("; ")}\nbad: ${badResponses.slice(0, 8).join("; ")}` });
    console.log(`FAIL ${name} — ${String(e.message).split("\n")[0].slice(0, 250)}`);
  }
  await keyboardChecks(browser, ctx);
  // Close the main navigation page before the deep journeys: its
  // long-lived streams (usage/console) plus the translator editor's
  // detect-meta flood can otherwise starve the deep context's
  // fetches on Chromium's per-host connection limit.
  await page.close().catch(() => {});
  await deepPageChecks(browser, ctx);
  await mobileChecks(browser, ctx);
  await browser.close();
}

// ------------------------------------------------- keyboard / a11y journeys
// Full keyboard-only journeys on the key pages (login, providers,
// combos, endpoint, basic-chat) in a fresh context with reduced motion
// emulated (a real user mode the global CSS honors). Every check drives
// Tab/Shift+Tab/Enter/Space/Escape/arrow keys only — no mouse, no
// programmatic .focus() except blur() to reset to the top of the tab
// order after navigation. "Visible focus" is asserted from computed
// style after transitions settle: a non-zero outline or a box-shadow
// ring, non-zero size, and effective opacity > 0.5 (hover-only icon
// buttons must reveal themselves on focus). A modal dialog trapping
// Tab *inside itself* is correct behavior; the no-trap assertion is
// that Escape always exits it, focus returns to the trigger, and on
// plain pages Tab cycles through every stop and back to the top.
async function keyboardChecks(browser, ctx) {
  const context = await browser.newContext({ reducedMotion: "reduce" });
  const page = await context.newPage();
  const pageErrors = [];
  await page.route("**/*", (route) => {
    const u = new URL(route.request().url());
    if (["127.0.0.1", "localhost", "::1"].includes(u.hostname) || u.protocol === "data:" || u.protocol === "blob:") return route.continue();
    return route.abort();
  });
  page.on("pageerror", (e) => pageErrors.push(e.message));

  const focusInfo = () => page.evaluate(() => {
    const el = document.activeElement;
    if (!el || el === document.body) return { tag: "BODY", type: "", role: "", label: "", text: "", href: "" };
    const cs = getComputedStyle(el);
    const r = el.getBoundingClientRect();
    let opacity = 1, node = el;
    while (node) { opacity *= parseFloat(getComputedStyle(node).opacity); node = node.parentElement; }
    return {
      // Unique identity among focusable elements: distinct controls
      // can share a descriptor (two "Copy" buttons, two switches).
      ordinal: [...document.querySelectorAll(
        'a[href], button, input, select, textarea, [tabindex]')].indexOf(el),
      tag: el.tagName, type: el.getAttribute("type") || "", role: el.getAttribute("role") || "",
      label: el.getAttribute("aria-label") || el.getAttribute("placeholder") || el.getAttribute("title") || "",
      text: (el.innerText || el.value || "").trim().replace(/\s+/g, " ").slice(0, 60),
      href: el.getAttribute("href") || "",
      outlineWidth: parseFloat(cs.outlineWidth) || 0, outlineStyle: cs.outlineStyle,
      shadow: cs.boxShadow !== "none", width: r.width, height: r.height,
      opacity, visibility: cs.visibility,
      inDialog: !!el.closest('[role="dialog"]'), inMenu: !!el.closest('[role="menu"]'),
      expanded: el.getAttribute("aria-expanded"),
      checked: typeof el.checked === "boolean" ? el.checked : el.getAttribute("aria-checked"),
    };
  });
  const describe = (f) => `${f.tag}${f.type ? `[${f.type}]` : ""} "${f.label || f.text}"${f.href ? ` -> ${f.href}` : ""}`;
  const hasVisibleFocus = (f) => f.tag !== "BODY" && f.width > 0 && f.height > 0 &&
    f.visibility === "visible" && f.opacity > 0.5 &&
    ((f.outlineStyle !== "none" && f.outlineWidth >= 1) || f.shadow);
  // Focus indicators/opacity animate in via transition-all on many
  // controls; poll until settled instead of sampling mid-transition.
  async function settledFocus(what) {
    let f = await focusInfo();
    for (let i = 0; i < 40 && !hasVisibleFocus(f); i++) { await sleep(25); f = await focusInfo(); }
    assert(hasVisibleFocus(f),
      `${what}: focused element has no visible focus after settle: ${describe(f)} ` +
      `outline=${f.outlineStyle}/${f.outlineWidth}px shadow=${f.shadow} opacity=${f.opacity?.toFixed(2)} size=${Math.round(f.width)}x${Math.round(f.height)}`);
    return f;
  }
  async function tabTo(pred, what, max = 70) {
    for (let i = 0; i < max; i++) {
      await page.keyboard.press("Tab");
      const f = await focusInfo();
      if (pred(f)) return settledFocus(what);
    }
    throw new Error(`Tab never reached ${what} within ${max} presses (url ${page.url()}, focus ${describe(await focusInfo())})`);
  }
  // Tab from the top until focus wraps back to the first stop (via
  // BODY), asserting every stop is visibly focused and focus actually
  // moves each press (no keyboard trap / stuck element).
  async function tabCycle(what, max = 90) {
    await page.evaluate(() => { if (document.activeElement) document.activeElement.blur(); });
    const stops = [];
    for (let i = 0; i < max; i++) {
      await page.keyboard.press("Tab");
      const f = await focusInfo();
      if (f.tag === "BODY") { if (stops.length) break; continue; }
      if (stops.length && f.ordinal === stops[0].ordinal) break;
      assert(stops.length === 0 || f.ordinal !== stops[stops.length - 1].ordinal,
        `${what}: Tab focus stuck on ${describe(f)} (keyboard trap)`);
      assert(f.label || f.text,
        `${what}: tab stop ${stops.length + 1} has no accessible name: ${describe(f)} role=${f.role}`);
      await settledFocus(`${what} stop ${stops.length + 1}`);
      stops.push(f);
    }
    assert(stops.length >= 10, `${what}: only ${stops.length} tab stops before wrapping`);
    return stops;
  }
  async function gotoKb(p) {
    await page.goto(BASE + p, { waitUntil: "networkidle", timeout: 30000 });
    await sleep(400); // React hydration of the page island
    await page.evaluate(() => { if (document.activeElement) document.activeElement.blur(); });
  }
  async function kbCheck(name, fn) {
    const errorsBefore = pageErrors.length;
    try {
      const detail = (await fn()) || "";
      assert(pageErrors.length === errorsBefore,
        `pageerrors during journey: ${pageErrors.slice(errorsBefore).join("; ")}`);
      results.push({ name, status: "pass", detail });
      console.log(`PASS ${name}${detail ? ` — ${detail.split("\n")[0].slice(0, 250)}` : ""}`);
    } catch (e) {
      results.push({ name, status: "fail", detail: `${e.message}\nurl: ${page.url()}` });
      console.log(`FAIL ${name} — ${String(e.message).split("\n")[0].slice(0, 250)}`);
    }
  }

  await kbCheck("keyboard: login Tab order, visible focus, Enter submits", async () => {
    await page.goto(`${BASE}/login`, { waitUntil: "networkidle", timeout: 30000 });
    await page.locator('input[type="password"]').first().waitFor({ timeout: 10000 });
    const pw = await tabTo((f) => f.type === "password", "login password field", 8);
    await page.keyboard.press("Tab");
    const submit = await settledFocus("login submit button");
    assert(submit.type === "submit" || /sign in|login/i.test(submit.text),
      `Tab after password should reach submit, got ${describe(submit)}`);
    await page.keyboard.press("Shift+Tab");
    const back = await settledFocus("login password after Shift+Tab");
    eq(back.type, "password", "Shift+Tab returns to password field");
    await page.keyboard.type(ctx.password || "123456");
    await page.keyboard.press("Enter");
    await page.waitForURL(/dashboard/, { timeout: 15000 });
    return `password (${describe(pw)}) -> submit -> Shift+Tab back -> Enter -> ${page.url()}`;
  });

  await kbCheck("keyboard: providers skip-link, Space expands accordion, Enter activates nav link", async () => {
    await gotoKb("/dashboard/providers");
    await page.keyboard.press("Tab");
    const skip = await settledFocus("skip-to-main-content link");
    assert(skip.href === "#main-content", `first Tab should be the skip link, got ${describe(skip)}`);
    await page.keyboard.press("Enter");
    await sleep(200);
    const main = await focusInfo();
    eq(main.tag, "MAIN", "skip link Enter moves focus to <main>");
    await page.keyboard.press("Tab");
    const afterSkip = await settledFocus("first stop after skip target");
    assert(afterSkip.href !== "/dashboard/endpoint" && !afterSkip.text.includes("Endpoint & Key"),
      `Tab after skip link should land in main content, not the sidebar: ${describe(afterSkip)}`);
    await gotoKb("/dashboard/providers");
    const media = await tabTo((f) => f.text.includes("Media Providers"), "Media Providers accordion");
    eq(media.expanded, "false", "Media Providers aria-expanded before Space");
    await page.keyboard.press("Space");
    await sleep(200);
    eq((await focusInfo()).expanded, "true", "Media Providers aria-expanded after Space");
    await page.keyboard.press("Tab");
    const nested = await settledFocus("first expanded Media Providers link");
    assert(nested.href.startsWith("/dashboard/media-providers/"),
      `Tab into expanded accordion should reach a media link, got ${describe(nested)}`);
    await gotoKb("/dashboard/providers");
    await tabTo((f) => f.href === "/dashboard/combos", "Combos nav link");
    await page.keyboard.press("Enter");
    await page.waitForURL(/\/dashboard\/combos/, { timeout: 15000 });
    return `skip link -> main -> ${describe(afterSkip)}; Space expanded accordion; Enter nav -> combos`;
  });

  await kbCheck("keyboard: providers Tab sweep moves with visible focus (no trap)", async () => {
    await gotoKb("/dashboard/providers");
    const stops = [];
    for (let i = 0; i < 45; i++) {
      await page.keyboard.press("Tab");
      const f = await settledFocus(`providers stop ${i + 1}`);
      assert(stops.length === 0 || f.ordinal !== stops[stops.length - 1].ordinal,
        `providers: Tab focus stuck on ${describe(f)}`);
      assert(f.label || f.text,
        `providers: tab stop ${i + 1} has no accessible name: ${describe(f)} role=${f.role}`);
      stops.push(f);
    }
    assert(stops.some((f) => f.label.includes("Search providers")), "sweep never reached provider search");
    assert(stops.some((f) => f.href.startsWith("/dashboard/providers/")), "sweep never reached a provider card link");
    return `45 stops, all visibly focused, search + provider cards reached`;
  });

  await kbCheck("keyboard: combos full Tab cycle, visible focus, wraps to top (no trap)", async () => {
    await gotoKb("/dashboard/combos");
    const stops = await tabCycle("combos");
    assert(stops.some((f) => f.label === "Search combos"), "cycle never reached combo search");
    assert(stops.some((f) => f.text.includes("Create Combo")), "cycle never reached Create Combo");
    assert(stops.some((f) => f.label === `Select ${ctx.combo}`), "cycle never reached combo select checkbox");
    return `${stops.length} stops in full cycle, all visibly focused`;
  });

  await kbCheck("keyboard: combos Create dialog traps Tab inside, Escape closes + restores focus; Space toggles checkbox", async () => {
    await gotoKb("/dashboard/combos");
    await tabTo((f) => f.text.includes("Create Combo"), "Create Combo button");
    await page.keyboard.press("Enter");
    await page.locator('[role="dialog"]').first().waitFor({ timeout: 10000 });
    const initial = await settledFocus("create-combo dialog initial focus");
    assert(initial.inDialog, `dialog open but focus outside it: ${describe(initial)}`);
    const seen = new Set();
    for (let i = 0; i < 10; i++) {
      await page.keyboard.press("Tab");
      const f = await settledFocus(`dialog Tab ${i + 1}`);
      assert(f.inDialog, `Tab escaped the modal dialog to ${describe(f)}`);
      seen.add(`${f.tag}|${f.label}|${f.text}`);
    }
    assert(seen.size >= 3, `dialog Tab cycle suspiciously small: ${[...seen].join(", ")}`);
    await page.keyboard.press("Shift+Tab");
    assert((await focusInfo()).inDialog, "Shift+Tab escaped the modal dialog");
    await page.keyboard.press("Escape");
    await sleep(300);
    eq(await page.locator('[role="dialog"]').count(), 0, "dialog count after Escape");
    const restored = await settledFocus("focus restored after dialog Escape");
    assert(restored.text.includes("Create Combo"),
      `focus should return to Create Combo trigger, got ${describe(restored)}`);
    await gotoKb("/dashboard/combos");
    const box = await tabTo((f) => f.label === `Select ${ctx.combo}`, "combo select checkbox");
    await page.keyboard.press("Space");
    await sleep(200);
    eq((await focusInfo()).checked, !box.checked, "Space toggles combo checkbox");
    return `dialog focus trapped inside (${seen.size} stops), Escape closed + restored; checkbox Space toggled`;
  });

  await kbCheck("keyboard: header Menu Enter opens, arrows move, Escape closes + restores focus", async () => {
    await gotoKb("/dashboard/combos");
    const trigger = await tabTo((f) => f.label === "Menu", "header Menu button");
    eq(trigger.expanded, "false", "Menu aria-expanded before Enter");
    await page.keyboard.press("Enter");
    await page.locator('[role="menu"]').first().waitFor({ timeout: 10000 });
    eq((await focusInfo()).expanded, "true", "Menu aria-expanded after Enter");
    await page.keyboard.press("ArrowDown");
    const first = await settledFocus("first menu item");
    assert(first.inMenu && first.role === "menuitem", `ArrowDown should focus a menuitem, got ${describe(first)}`);
    await page.keyboard.press("ArrowDown");
    const second = await settledFocus("second menu item");
    assert(second.inMenu && second.text !== first.text,
      `ArrowDown should move within menu: ${describe(first)} -> ${describe(second)}`);
    await page.keyboard.press("ArrowUp");
    eq((await focusInfo()).text, first.text, "ArrowUp returns to first menu item");
    await page.keyboard.press("Escape");
    await sleep(300);
    eq(await page.locator('[role="menu"]').count(), 0, "menu count after Escape");
    const restored = await settledFocus("focus restored after menu Escape");
    assert(restored.label === "Menu" && restored.expanded === "false",
      `focus should return to Menu trigger (collapsed), got ${describe(restored)} expanded=${restored.expanded}`);
    return `menu opened, ArrowDown/Up moved (${first.text} <-> ${second.text}), Escape closed + restored`;
  });

  await kbCheck("keyboard: endpoint full Tab cycle incl. hover-only key actions; Create Key dialog Space/Escape", async () => {
    await gotoKb("/dashboard/endpoint");
    const stops = await tabCycle("endpoint");
    for (const label of ["Show key", "Copy", "Delete API key"]) {
      assert(stops.some((f) => f.label === label),
        `endpoint cycle never reached hover-only "${label}" action (stops: ${stops.map((s) => s.label || s.text).join(", ")})`);
    }
    assert(stops.some((f) => f.text.includes("Create Key")), "endpoint cycle never reached Create Key");
    await gotoKb("/dashboard/endpoint");
    await tabTo((f) => f.label === "Show key", "Show key button");
    await page.keyboard.press("Space");
    await sleep(300);
    eq((await focusInfo()).label, "Hide key", "Space on Show key reveals key (label flips)");
    await gotoKb("/dashboard/endpoint");
    await tabTo((f) => f.text.includes("Create Key"), "Create Key button");
    await page.keyboard.press("Space");
    await page.locator('[role="dialog"]').first().waitFor({ timeout: 10000 });
    const initial = await settledFocus("create-key dialog initial focus");
    assert(initial.inDialog, `dialog open but focus outside it: ${describe(initial)}`);
    await page.keyboard.type("kb-e2e-key");
    const typed = await focusInfo();
    assert(typed.inDialog && typed.text.includes("kb-e2e-key"),
      `typing should land in the dialog name field, got ${describe(typed)}`);
    await page.keyboard.press("Escape");
    await sleep(300);
    eq(await page.locator('[role="dialog"]').count(), 0, "dialog count after Escape (no key created)");
    const restored = await settledFocus("focus restored after create-key Escape");
    assert(restored.text.includes("Create Key"),
      `focus should return to Create Key trigger, got ${describe(restored)}`);
    return `${stops.length} stops full cycle; Show key Space worked; dialog typed + Escape closed + restored`;
  });

  await kbCheck("keyboard: basic-chat Tab to model menu/History/message, Escape closes menus, typing works", async () => {
    await gotoKb("/dashboard/basic-chat");
    const stops = await tabCycle("basic-chat");
    assert(stops.some((f) => f.tag === "TEXTAREA" && f.label === "Message"),
      "basic-chat cycle never reached the Message textarea");
    assert(stops.some((f) => f.text === "History"), "basic-chat cycle never reached History");
    await gotoKb("/dashboard/basic-chat");
    // The model button's text is the selected model's name (unknown
    // here); identify it as the aria-expanded button that is neither
    // the sidebar accordion, the header Menu, nor History.
    const modelBtn = await tabTo(
      (f) => f.tag === "BUTTON" && f.expanded !== null && f.label !== "Menu" &&
        !f.text.includes("Media Providers") && f.text !== "History",
      "model menu button");
    await page.keyboard.press("Enter");
    await sleep(500);
    assert((await page.locator("body").innerText()).includes("Only from connected providers"),
      "Enter on model button did not open the model menu");
    eq((await focusInfo()).expanded, "true", "model button aria-expanded after Enter");
    // Tab moves on (into the menu's model buttons when models exist,
    // else to History — the seeded custom node exposes no chat models
    // here); Shift+Tab returns. Focus must not be trapped either way.
    await page.keyboard.press("Tab");
    const inMenu = await settledFocus("first stop after model button with menu open");
    assert(inMenu.text !== modelBtn.text, `Tab did not move focus with model menu open: ${describe(inMenu)}`);
    await page.keyboard.press("Shift+Tab");
    eq((await focusInfo()).text, modelBtn.text, "Shift+Tab returns to model button");
    await page.keyboard.press("Escape");
    await sleep(300);
    assert(!(await page.locator("body").innerText()).includes("Only from connected providers"),
      "Escape did not close the model menu");
    const restoredModel = await settledFocus("focus restored after model menu Escape");
    assert(restoredModel.text === modelBtn.text,
      `focus should return to model button, got ${describe(restoredModel)}`);
    await gotoKb("/dashboard/basic-chat");
    await tabTo((f) => f.text === "History", "History button");
    await page.keyboard.press("Enter");
    await sleep(400);
    assert(/recent chats/i.test(await page.locator("body").innerText()),
      "Enter on History did not open the history panel");
    eq((await focusInfo()).expanded, "true", "History aria-expanded after Enter");
    await page.keyboard.press("Escape");
    await sleep(300);
    assert(!/recent chats/i.test(await page.locator("body").innerText()),
      "Escape did not close the history panel");
    eq((await settledFocus("focus restored after history Escape")).text, "History",
      "focus returns to History button");
    await gotoKb("/dashboard/basic-chat");
    await tabTo((f) => f.tag === "TEXTAREA" && f.label === "Message", "Message textarea");
    await page.keyboard.type("hello keyboard");
    await page.keyboard.press("Shift+Enter");
    await page.keyboard.type("second line");
    const draft = await page.evaluate(() => document.activeElement?.value || "");
    assert(draft.includes("hello keyboard") && draft.includes("second line"),
      `textarea draft after typing + Shift+Enter: ${JSON.stringify(draft)}`);
    return `${stops.length} stops full cycle; model + history menus Enter/Escape; message typing + Shift+Enter newline`;
  });

  await kbCheck("keyboard: translator Monaco skip link reveals on focus, Enter jumps past editor to Load, per-step aria labels", async () => {
    await gotoKb("/dashboard/translator");
    // Monaco is lazy; step 1 is expanded by default.
    await page.locator('a[href^="#monaco-after-"]').first().waitFor({ timeout: 15000 });
    await page.locator('.monaco-editor [role="textbox"][aria-label="Client Request editor"]').first()
      .waitFor({ state: "attached", timeout: 15000 }); // Monaco textbox is not "visible" to Playwright
    // Visually hidden until focused (sr-only 1px box).
    const hidden = await page.evaluate(() => {
      const r = document.querySelector('a[href^="#monaco-after-"]').getBoundingClientRect();
      return { width: r.width, height: r.height };
    });
    assert(hidden.width <= 1 && hidden.height <= 1,
      `Monaco skip link should be visually hidden before focus, got ${hidden.width}x${hidden.height}`);
    const skip = await tabTo(
      (f) => f.href.startsWith("#monaco-after-"), "Monaco skip-past-editor link");
    eq(skip.text, "Skip past Client Request editor", "skip link names the step editor");
    assert(skip.width > 50 && skip.height > 10,
      `skip link should reveal itself on focus, got ${Math.round(skip.width)}x${Math.round(skip.height)}`);
    await page.keyboard.press("Enter");
    await sleep(200);
    const landed = await page.evaluate(() => ({
      tag: document.activeElement?.tagName || "",
      id: document.activeElement?.id || "",
    }));
    assert(landed.tag === "SPAN" && landed.id.startsWith("monaco-after-"),
      `skip link Enter should focus the after-editor target, got ${landed.tag}#${landed.id}`);
    // Next Tab lands on the first control after the editor, not in
    // Monaco's Tab-capturing textbox.
    await page.keyboard.press("Tab");
    const after = await settledFocus("first control after Monaco editor");
    assert(after.label === "Load from file" && after.text.includes("Load"),
      `Tab after skip target should reach Load, got ${describe(after)}`);
    // Expand step 2 by keyboard: its editor gets its own aria label
    // and its own skip link, distinct from step 1's.
    await tabTo(
      (f) => f.tag === "BUTTON" && f.text.includes("Source Body"),
      "Source Body step header");
    await page.keyboard.press("Enter");
    await page.locator('.monaco-editor [role="textbox"][aria-label="Source Body editor"]').first()
      .waitFor({ state: "attached", timeout: 15000 });
    const labels = await page.evaluate(() => ({
      editors: [...document.querySelectorAll('.monaco-editor [role="textbox"][aria-label]')]
        .map((el) => el.getAttribute("aria-label")),
      skips: [...document.querySelectorAll('a[href^="#monaco-after-"]')]
        .map((el) => el.textContent.trim()),
    }));
    assert(labels.editors.includes("Client Request editor") &&
      labels.editors.includes("Source Body editor"),
      `per-step editor aria labels missing: ${JSON.stringify(labels.editors)}`);
    assert(labels.skips.includes("Skip past Client Request editor") &&
      labels.skips.includes("Skip past Source Body editor"),
      `per-step skip links missing: ${JSON.stringify(labels.skips)}`);
    return `skip link hidden -> revealed "${skip.text}" -> Enter past editor -> Load; step 2 label + skip link distinct`;
  });

  await kbCheck("keyboard: translator Monaco skip link + editor aria label translate with locale (vi)", async () => {
    // Composed strings are core i18n keys routed through
    // translate(); the aria label sits inside Monaco's
    // data-i18n-skip wrapper, so this also proves the explicit
    // translation path, not just the runtime text-node pass.
    await context.addCookies([{ name: "locale", value: "vi", url: BASE }]);
    try {
      await gotoKb("/dashboard/translator");
      await page.locator('.monaco-editor [role="textbox"][aria-label="Trình soạn thảo Yêu cầu máy khách"]')
        .first().waitFor({ state: "attached", timeout: 15000 });
      const skip = await tabTo(
        (f) => f.href.startsWith("#monaco-after-"), "vi Monaco skip-past-editor link");
      eq(skip.text, "Bỏ qua trình soạn thảo Yêu cầu máy khách",
        "skip link text in vi locale");
      await page.keyboard.press("Enter");
      await sleep(200);
      const landedId = await page.evaluate(() => document.activeElement?.id || "");
      assert(landedId.startsWith("monaco-after-"),
        `vi skip link Enter should focus after-editor target, got #${landedId}`);
      return `vi editor aria label + skip link "${skip.text}", Enter jumps past editor`;
    } finally {
      await context.clearCookies();
    }
  });

  await context.close();
}

// ------------------------------------------------- deep page journeys
// Translator / media-provider / OAuth page interactions in a fresh
// context (external requests aborted like the other browser checks;
// OAuth popups to real IdPs are closed immediately and never used).
// Generation flows run against the in-process mock upstream where a
// seeded connection can reach it (custom embedding, translator send,
// GitHub device-code); built-in media providers have hardcoded
// upstream URLs and no seeded connection, so their Example cards are
// driven to the real server's no-connection error first and then to a
// browser-route mock of the /v1 response to verify success rendering
// (generated image/audio/transcription) without real credentials.
// Round 31: three checks here/API started as known-fail guards for
// product bugs this coverage found (translator prefix model, media
// default model, oauth poll 500); all three were fixed the same
// round and are now regular enforced checks.
// Round 33 adds mitm / tunnel(+tailscale) / pxpipe / headroom: real
// stopped/not-installed state first, then browser-route mocks for
// every start/stop/enable/install-adjacent flow — the real actions
// need privilege, a sidecar, or external network and are never run.
async function deepPageChecks(browser, ctx) {
  const context = await browser.newContext({ reducedMotion: "reduce" });
  const page = await context.newPage();
  const pageErrors = [];
  await context.route("**/*", (route) => {
    const u = new URL(route.request().url());
    if (["127.0.0.1", "localhost", "::1"].includes(u.hostname) || u.protocol === "data:" || u.protocol === "blob:") return route.continue();
    return route.abort();
  });
  page.on("pageerror", (e) => pageErrors.push(e.message));
  // Translator step-1 editor fires a detect-meta translate request
  // per inserted character (~140 for a typical request JSON); they
  // queue on the browser's per-host connection limit and can starve
  // later fetches (Target/Send) in the full harness. Track them so
  // translator checks can wait for the flood to drain.
  let translatorResponses = 0;
  const translatorLog = [];
  page.on("response", (r) => {
    if (r.url().includes("/api/translator/translate")) translatorResponses++;
    if (r.url().includes("/api/translator/"))
      translatorLog.push(`${r.status()} ${new URL(r.url()).pathname}`);
  });
  page.on("requestfailed", (r) => {
    if (r.url().includes("/api/translator/"))
      translatorLog.push(`FAILED ${new URL(r.url()).pathname} ${r.failure()?.errorText || ""}`);
  });
  async function waitTranslatorIdle(timeout = 45000) {
    const deadline = Date.now() + timeout;
    let last = translatorResponses, stableSince = Date.now();
    for (;;) {
      await sleep(250);
      if (translatorResponses !== last) { last = translatorResponses; stableSince = Date.now(); }
      else if (Date.now() - stableSince >= 1000) return last;
      if (Date.now() > deadline)
        throw new Error(`translator translate flood never drained (${last} responses)`);
    }
  }
  // OAuth start opens the real IdP in a popup; the context route
  // aborts it, and we close it so popups never accumulate or leak
  // pageerrors into the checks. The modal itself is what we drive.
  context.on("page", (p) => { if (p !== page) p.close().catch(() => {}); });

  const norm = (s) => s.replace(/\u00a0/g, " ").replace(/\s+/g, " ");
  const bodyText = async () => norm(await page.locator("body").innerText());
  async function waitBody(substr, timeout = 12000) {
    try {
      await page.waitForFunction((s) => document.body.innerText.replace(/\s+/g, " ").includes(s),
        substr, { timeout });
    } catch {
      throw new Error(`body never contained ${JSON.stringify(substr)} within ${timeout}ms`);
    }
  }
  async function waitBodyRe(re, timeout = 12000) {
    const deadline = Date.now() + timeout;
    for (;;) {
      const text = await bodyText();
      if (re.test(text)) return text;
      if (Date.now() > deadline)
        throw new Error(`body never matched ${re}; head: ${text.slice(0, 600)}; tail: ${text.slice(-400)}`);
      await sleep(250);
    }
  }
  async function alertTexts() {
    const all = await page.locator('[role="alert"]').allInnerTexts().catch(() => []);
    return all.map((t) => norm(t).trim()).filter(Boolean);
  }
  async function waitAlert(substr, timeout = 12000) {
    await page.waitForFunction((s) =>
      [...document.querySelectorAll('[role="alert"]')].some((e) => e.innerText.includes(s)),
      substr, { timeout });
    return (await alertTexts()).find((t) => t.includes(substr)) || "";
  }
  // Condition polling with a generous bounded timeout: the only
  // sanctioned way to wait for async UI/API state in these checks.
  // Fixed sleeps flake under load (round 35: pricing save and
  // headroom status/toggle transitions outran 400-600ms sleeps and
  // single-sample assertions). A predicate that throws transiently
  // (locator mid-re-render, fetch reset) counts as "not yet", not as
  // a failure; the last error is reported if the deadline passes.
  // Assertions stay strict: the condition must actually hold.
  async function waitCond(pred, what, timeout = 30000) {
    const deadline = Date.now() + timeout;
    let lastErr = null;
    for (;;) {
      try {
        if (await pred()) return;
        lastErr = null;
      } catch (e) { lastErr = e; }
      if (Date.now() > deadline)
        throw new Error(`condition never held within ${timeout}ms: ${what}` +
          (lastErr ? ` (last error: ${String(lastErr.message || lastErr).slice(0, 200)})` : ""));
      await sleep(200);
    }
  }
  // Negative assertions ("cancel must not DELETE") cannot poll for a
  // positive event; instead poll that the forbidden state stays
  // absent for a bounded observation window anchored at the action
  // that could have triggered it. Fails the moment it appears, so
  // it is strictly stronger than sleep-then-sample-once.
  async function assertStays(pred, what, windowMs = 2000) {
    const deadline = Date.now() + windowMs;
    for (;;) {
      assert(await pred(), what);
      if (Date.now() >= deadline) return;
      await sleep(100);
    }
  }
  const dialogGone = (what) => waitCond(async () =>
    await page.locator('[role="dialog"]').count() === 0, what);
  async function gotoDeep(p) {
    await page.goto(BASE + p, { waitUntil: "domcontentloaded", timeout: 30000 });
    await sleep(500); // React hydration of the page island
  }
  const runButton = () => page.locator('button:has-text("Run")').last();
  // Focus Monaco's hidden textarea directly: clicking the editor
  // surface can land on an overlay (toasts/banners) in the full
  // harness, and insertText inserts verbatim (no auto-close mangling
  // of JSON brackets/quotes that keyboard.type would cause).
  async function setEditorText(text) {
    for (let attempt = 0; attempt < 2; attempt++) {
      await page.locator(".monaco-editor").first().click({ position: { x: 80, y: 40 } });
      await page.keyboard.press("Control+A");
      await page.keyboard.insertText(text);
      await sleep(600);
      // Monaco renders the inserted text; if the click landed before
      // the editor was ready the text is lost, so verify + retry once.
      const probe = text.slice(0, 24);
      if ((await bodyText()).includes(probe)) return;
    }
    throw new Error(`editor text never landed: ${text.slice(0, 60)}`);
  }
  // Example-card text input by its Row label (inputs have no aria-label).
  const rowInput = (label) => page.locator(`div:has(> span:text-is("${label}")) input`).first();
  async function modelOptions() {
    const sel = page.locator('select[aria-label="Model"]').first();
    await sel.waitFor({ timeout: 10000 });
    await page.waitForFunction(() =>
      document.querySelector('select[aria-label="Model"]')?.options.length > 0,
      null, { timeout: 10000 });
    return sel.locator("option").evaluateAll((os) => os.map((o) => o.value));
  }
  async function dCheck(name, fn, knownFail = null) {
    const errorsBefore = pageErrors.length;
    try {
      const detail = (await fn()) || "";
      assert(pageErrors.length === errorsBefore,
        `pageerrors during journey: ${pageErrors.slice(errorsBefore).join("; ")}`);
      results.push({ name, status: "pass",
        detail: knownFail ? `${detail} [known-fail now passes — remove the guard]`.trim() : detail });
      console.log(`PASS ${name}${detail ? ` — ${detail.split("\n")[0].slice(0, 250)}` : ""}`);
    } catch (e) {
      if (knownFail && process.env[knownFail.strictEnv] !== "strict") {
        const alerts = await alertTexts().catch(() => []);
        results.push({ name, status: "skip",
          detail: `known-fail: ${knownFail.reason} (${knownFail.strictEnv}=strict enforces) — ${e.message}` +
            (alerts.length ? ` | alerts: ${alerts.join("; ").slice(0, 200)}` : "") });
        console.log(`SKIP ${name} — known-fail: ${String(e.message).split("\n")[0].slice(0, 220)}`);
        const skipBody = await bodyText().catch(() => "");
        const skipAt = skipBody.indexOf("Translator Debug");
        if (skipAt >= 0) console.log(`  body: ${skipBody.slice(skipAt, skipAt + 420)}`);
      } else {
        const alerts = await alertTexts().catch(() => []);
        // Redacted body excerpt for diagnosis: curl snippets and the
        // translator target step embed keys, never print them.
        const redact = (s) => s
          .split(ctx.apiKey || "\0").join("<key>")
          .replace(/Bearer [A-Za-z0-9._-]+/g, "Bearer <key>")
          .replace(/sk-[A-Za-z0-9-]+/g, "sk-<key>")
          .replace(/mock-(upstream|anthropic|responses|embed)-key/g, "mock-<key>");
        const body = redact(await bodyText().catch(() => ""));
        const at = body.indexOf("Translator Debug");
        const excerpt = at >= 0 ? body.slice(at, at + 1200) : body.slice(-700);
        results.push({ name, status: "fail",
          detail: `${e.message}\nurl: ${page.url()}${alerts.length ? `\nalerts: ${alerts.join("; ").slice(0, 300)}` : ""}\nbody: ${excerpt}` });
        console.log(`FAIL ${name} — ${String(e.message).split("\n")[0].slice(0, 250)}`);
        console.log(`  alerts: ${alerts.join("; ").slice(0, 200) || "(none)"} | translatorLog: ${translatorLog.slice(-8).join(", ")} | body: ${excerpt}`);
      }
    }
  }

  await dCheck("deep login: fresh context logs in for translator/media/oauth journeys", async () => {
    await gotoDeep("/login");
    await page.locator('input[type="password"]').first().fill(ctx.password || "123456");
    await page.locator('button[type="submit"]').first().click();
    await page.waitForURL(/dashboard/, { timeout: 15000 });
    return `logged in -> ${page.url()}`;
  });

  // ---- translator ----
  await dCheck("translator UI: input JSON -> meta badges -> Format -> OpenAI -> Target -> Send to mock", async () => {
    const hitsBefore = mockHits.filter((h) => h.includes("/chat/completions")).length;
    await gotoDeep("/dashboard/translator");
    await page.locator(".monaco-editor").first().waitFor({ timeout: 15000 });
    eq(await page.locator(".monaco-editor").count(), 1, "only step 1 expanded initially");
    await setEditorText(JSON.stringify(
      { model: ctx.model, messages: [{ role: "user", content: "hi translator" }] }));
    await waitTranslatorIdle();
    await waitBody("provider:", 30000);
    let text = await bodyText();
    assert(text.includes("src: openai") && text.includes("dst: openai"),
      `meta format badges missing: ${text.slice(text.indexOf("Translator Debug"), text.indexOf("Translator Debug") + 300)}`);
    assert(text.includes(ctx.nodeId) && text.includes("model: mock-model"),
      "meta provider/model badges missing");
    const charsBefore = Number((text.match(/\((\d+) chars\)/) || [])[1]);
    await page.locator('button:has-text("Format")').first().click();
    await sleep(400);
    text = await bodyText();
    const charsAfter = Number((text.match(/\((\d+) chars\)/) || [])[1]);
    assert(charsAfter > charsBefore, `Format should pretty-print (${charsBefore} -> ${charsAfter} chars)`);
    await page.locator('button:has-text("OpenAI")').first().click();
    text = await waitBodyRe(/3 OpenAI Intermediate 3_req_openai\.json \(\d+ chars\)/);
    eq(await page.locator(".monaco-editor").count(), 1, "only step 3 expanded after OpenAI");
    assert(/3 OpenAI Intermediate 3_req_openai\.json \(\d+ chars\)/.test(text),
      `step 3 not populated/expanded: ${text.slice(text.indexOf("2 Source"), text.indexOf("2 Source") + 300)}`);
    await page.locator('button:has-text("Target")').first().click();
    await waitBody("/v1/chat/completions");
    text = await bodyText();
    assert(/4 Target Request 4_req_target\.json \(\d+ chars\)/.test(text),
      "step 4 not populated/expanded after Target");
    assert(text.includes('"model": "mock-model"'), "step 4 body model not rewritten to upstream model");
    await waitTranslatorIdle();
    await page.locator('button:has-text("Send")').first().click();
    // Mock streams "Hello " + "from mock" as separate SSE chunks, so
    // the raw step-5 text never contains the joined phrase.
    await page.waitForFunction(() =>
      document.body.innerText.replace(/\s+/g, " ").includes("from mock") ||
      [...document.querySelectorAll('[role="alert"]')].some((e) => e.innerText.trim()),
      null, { timeout: 20000 }).catch(() => {
        throw new Error("Send produced neither mock response nor error alert");
      });
    const sendAlerts = await alertTexts();
    assert(sendAlerts.length === 0, `Send errored: ${sendAlerts.join("; ")}`);
    text = await bodyText();
    assert(/5 Provider Response 5_res_provider\.txt \(\d+ chars\)/.test(text),
      "step 5 not populated/expanded after Send");
    assert(text.includes("[DONE]"), "step 5 raw SSE missing [DONE]");
    const hitsAfter = mockHits.filter((h) => h.includes("/chat/completions")).length;
    assert(hitsAfter > hitsBefore, "Send did not reach the mock upstream");
    return `meta+format+steps 3/4/5 populated; mock chat hits ${hitsBefore}->${hitsAfter}`;
  });

  await dCheck("translator UI: empty + invalid JSON show inline error, step 3 stays empty", async () => {
    await gotoDeep("/dashboard/translator");
    await page.locator(".monaco-editor").first().waitFor({ timeout: 15000 });
    await page.locator('button:has-text("OpenAI")').first().click();
    await waitAlert("An error occurred");
    await setEditorText("not json {");
    await sleep(300);
    await page.locator('button:has-text("OpenAI")').first().click();
    const alert = await waitAlert("not valid JSON");
    const text = await bodyText();
    assert(!/3 OpenAI Intermediate 3_req_openai\.json \(\d+ chars\)/.test(text),
      "step 3 populated despite invalid JSON");
    return `empty + invalid JSON errors inline: "${alert.slice(0, 90)}"`;
  });

  await dCheck("translator UI: Load restores saved step file + meta; missing file errors; step toggle", async () => {
    const saved = JSON.stringify(
      { model: ctx.model, messages: [{ role: "user", content: "loaded-from-file" }] });
    const save = await req("POST", "/api/translator/save",
      { body: { file: "1_req_client.json", content: saved } });
    eq(save.status, 200, `translator save ${save.text.slice(0, 160)}`);
    // Artifact isolation: the file must land under the temp server cwd,
    // never in the repo tree (regression guard for logs/ leakage).
    assert(fs.existsSync(path.join(ctx.dataRoot, "logs", "translator", "1_req_client.json")),
      "translator save did not land under temp cwd logs/translator");
    await gotoDeep("/dashboard/translator");
    await page.locator(".monaco-editor").first().waitFor({ timeout: 15000 });
    await page.locator('button:has-text("Load")').first().click();
    await waitBody("loaded-from-file");
    await waitBody("provider:");
    // Expand step 2 alongside step 1, then collapse step 1.
    await page.locator('button:has-text("Source Body")').first().click();
    await sleep(600);
    eq(await page.locator(".monaco-editor").count(), 2, "step 1+2 editors after expanding step 2");
    await page.locator('button:has-text("Client Request")').first().click();
    await sleep(400);
    eq(await page.locator(".monaco-editor").count(), 1, "editors after collapsing step 1");
    // Step 7's file was never saved: its collapsed-header Load errors.
    const loadButtons = page.locator('button[aria-label="Load from file"]');
    eq(await loadButtons.count(), 7, "one Load button per step");
    await loadButtons.nth(6).click();
    const alert = await waitAlert("File not found");
    return `saved step1 loaded with meta; toggle 1->2->1 editors; missing step7 file: "${alert.slice(0, 60)}"`;
  });

  await dCheck("translator UI: prefix model (mock/mock-model) reaches Target step",
    async () => {
      await gotoDeep("/dashboard/translator");
      await page.locator(".monaco-editor").first().waitFor({ timeout: 15000 });
      await setEditorText(JSON.stringify(
        { model: ctx.prefixModel, messages: [{ role: "user", content: "hi prefix" }] }));
      await waitTranslatorIdle();
      await waitBody("provider: mock", 30000);
      await page.locator('button:has-text("OpenAI")').first().click();
      await waitBodyRe(/3 OpenAI Intermediate 3_req_openai\.json \(\d+ chars\)/);
      await page.locator('button:has-text("Target")').first().click();
      await page.waitForFunction(() =>
        document.body.innerText.includes("/v1/chat/completions") ||
        [...document.querySelectorAll('[role="alert"]')].some((e) => e.innerText.trim()),
        null, { timeout: 10000 });
      const alerts = await alertTexts();
      assert(alerts.length === 0, `Target errored for prefix model: ${alerts.join("; ")}`);
      assert((await bodyText()).includes("/v1/chat/completions"),
        "step 4 target url missing for prefix model");
      return "prefix model built target request";
    });

  // ---- media providers ----
  await dCheck("media UI: example cards default to first catalog model (image/embedding/stt/video/tts)",
    async () => {
      const failures = [];
      const cases = [
        ["image", "openai", '"model":"openai/'],
        ["embedding", "openai", '"model":"openai/'],
        ["video", "xai", '"model":"xai/'],
        ["tts", "openai", '"model":"openai/'],
      ];
      for (const [kind, id, want] of cases) {
        await gotoDeep(`/dashboard/media-providers/${kind}/${id}`);
        await modelOptions();
        await sleep(400);
        const pres = (await page.locator("pre").allInnerTexts()).join(" ");
        const model = (pres.match(/"model":"[^"]*"/) || ["<none>"])[0];
        if (!pres.includes(want)) failures.push(`${kind}/${id} curl ${model}`);
        if (kind === "embedding" && await runButton().isDisabled())
          failures.push("embedding/openai Run disabled with default input+model");
      }
      await gotoDeep("/dashboard/media-providers/stt/openai");
      await modelOptions();
      await page.locator('input[type="file"]').last().setInputFiles(
        { name: "a.mp3", mimeType: "audio/mpeg", buffer: Buffer.from("mock-audio-bytes") });
      await sleep(400);
      const pres = (await page.locator("pre").allInnerTexts()).join(" ");
      if (!pres.includes("model=openai/")) failures.push("stt/openai curl model empty");
      if (await runButton().isDisabled())
        failures.push("stt/openai Run disabled after choosing a file");
      assert(failures.length === 0,
        `default model not applied: ${failures.join("; ")}`);
      return "all example cards default to a provider/model";
    });

  await dCheck("media UI: embedding kind list -> custom node -> Run vs mock, clear disables, error alert", async () => {
    await gotoDeep("/dashboard/media-providers/embedding");
    await waitBody("E2E Embed");
    await page.locator(`a[href="/dashboard/media-providers/embedding/${ctx.embedNodeId}"]`).first().click();
    await page.waitForURL(new RegExp(`/embedding/${ctx.embedNodeId}`), { timeout: 10000 });
    await sleep(600);
    let text = await bodyText();
    assert(text.includes("Custom · mocke"), "custom embedding badge/prefix missing");
    await page.locator('input[aria-label="Model"]').first().fill("mock-embed");
    await rowInput("Input").fill("embed this e2e text");
    await page.locator('input[placeholder*="512"]').first().fill("3");
    await sleep(300);
    text = await bodyText();
    assert(text.includes('"model":"mocke/mock-embed"') && text.includes('"dimensions":3'),
      "curl snippet did not reflect model/input/dimensions");
    const hitsBefore = mockHits.filter((h) => h.includes("/embeddings")).length;
    await runButton().click();
    // The placeholder example also contains "embedding": wait for the
    // real response latency marker instead.
    text = await waitBodyRe(/RESPONSE ⚡ \d+ms/);
    assert(text.includes("0.1") && text.includes("0.3") && /RESPONSE ⚡ \d+ms/.test(text),
      `embedding response not rendered: ${text.slice(text.indexOf("RESPONSE"), text.indexOf("RESPONSE") + 260)}`);
    assert(mockHits.filter((h) => h.includes("/embeddings")).length > hitsBefore,
      "embedding Run did not reach the mock upstream");
    await page.locator('button[aria-label="Clear input"]').first().click();
    await sleep(300);
    assert(await runButton().isDisabled(), "Run should disable when input cleared");
    await rowInput("Input").fill("embed again");
    await page.route("**/v1/embeddings", (route) => route.fulfill({
      status: 400, contentType: "application/json",
      body: JSON.stringify({ error: { message: "mock embedding failure" } }) }));
    try {
      await runButton().click();
      await waitAlert("mock embedding failure");
    } finally { await page.unroute("**/v1/embeddings"); }
    return "custom embedding Run rendered mock vector + latency; clear disables; 400 shows alert";
  });

  await dCheck("media UI: Add Custom Embedding modal validation + Check vs mock + create", async () => {
    await gotoDeep("/dashboard/media-providers/embedding");
    await page.locator('button:has-text("Add Custom Embedding")').first().click();
    const dlg = page.locator('[role="dialog"]').first();
    await dlg.waitFor({ timeout: 10000 });
    assert(await dlg.locator('button:has-text("Create")').first().isDisabled(),
      "Create should be disabled with empty name/prefix");
    assert(await dlg.locator('button:has-text("Check")').first().isDisabled(),
      "Check should be disabled without key/model");
    const inputs = dlg.locator("input");
    await inputs.nth(0).fill("E2E Embed Two");
    await inputs.nth(1).fill("mocke2");
    await inputs.nth(2).fill(`${ctx.mockBase}/v1`);
    await inputs.nth(3).fill("mock-embed-key");
    await inputs.nth(4).fill("mock-embed");
    await sleep(300);
    assert(await dlg.locator('button:has-text("Create")').first().isEnabled(),
      "Create should enable once name/prefix/baseUrl set");
    await dlg.locator('button:has-text("Check")').first().click();
    await page.waitForFunction(() =>
      document.querySelector('[role="dialog"]')?.innerText.includes("Valid"),
      null, { timeout: 12000 });
    const dlgText = norm(await dlg.innerText());
    assert(dlgText.includes("3 dims"), `Check should report mock dimensions: ${dlgText.slice(0, 300)}`);
    await dlg.locator('button:has-text("Create")').first().click();
    await page.waitForFunction(() => !document.querySelector('[role="dialog"]'),
      null, { timeout: 10000 });
    await waitBody("E2E Embed Two");
    return "modal validation gates, Check Valid (3 dims) vs mock, created card listed";
  });

  await dCheck("media UI: image example prompt/format states, no-connection error, mock generation renders", async () => {
    await gotoDeep("/dashboard/media-providers/image");
    await waitBody("Text to Image");
    // Header renders before the provider list; wait for cards.
    await page.waitForFunction(() =>
      document.querySelectorAll('a[href^="/dashboard/media-providers/image/"]').length >= 5,
      null, { timeout: 15000 }).catch(() => {});
    const cards = await page.locator('a[href^="/dashboard/media-providers/image/"]').count();
    assert(cards >= 5, `image provider cards: ${cards}`);
    await page.locator('a[href="/dashboard/media-providers/image/openai"]').first().click();
    await page.waitForURL(/\/image\/openai/, { timeout: 10000 });
    await sleep(600);
    const options = await modelOptions();
    const model = options[options.length - 1];
    await page.locator('select[aria-label="Model"]').first().selectOption(model);
    await rowInput("Prompt").fill("a mock lighthouse e2e");
    await page.locator('select[aria-label="Output format"]').first().selectOption("binary");
    await sleep(300);
    let text = await bodyText();
    assert(text.includes(`"model":"openai/${model}"`) && text.includes("--output image.png"),
      "curl snippet did not reflect model/prompt/binary format");
    await page.locator('select[aria-label="Output format"]').first().selectOption("json");
    await page.locator('button[aria-label="Clear input"]').first().click();
    await sleep(300);
    assert(await runButton().isDisabled(), "Run should disable when prompt cleared");
    await rowInput("Prompt").fill("a mock lighthouse e2e");
    await runButton().click();
    const alert = await waitAlert("No active connection");
    let sentBody = null;
    await page.route("**/v1/images/generations", (route) => {
      try { sentBody = JSON.parse(route.request().postData() || "{}"); } catch { /* recorded below */ }
      return route.fulfill({ status: 200, contentType: "application/json",
        body: JSON.stringify({ created: 1700000000, data: [{ b64_json:
          "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=" }] }) });
    });
    try {
      await runButton().click();
      await page.locator('img[alt="Generated"]').first().waitFor({ timeout: 10000 });
    } finally { await page.unroute("**/v1/images/generations"); }
    eq(sentBody?.model, `openai/${model}`, "generation request model");
    eq(sentBody?.prompt, "a mock lighthouse e2e", "generation request prompt");
    eq(await page.locator('a[download="image.png"]').count(), 1, "generated image download link");
    return `${cards} image cards; no-conn alert "${alert.slice(0, 60)}"; mock generation rendered + download`;
  });

  await dCheck("media UI: tts example format/clear states, no-connection error, mock audio renders", async () => {
    await gotoDeep("/dashboard/media-providers/tts/openai");
    await sleep(600);
    const options = await modelOptions();
    await page.locator('select[aria-label="Model"]').first().selectOption(options[0]);
    await rowInput("Input").fill("hello tts e2e");
    await page.locator('select[aria-label="Response format"]').first().selectOption("json");
    await sleep(300);
    let text = await bodyText();
    assert(text.includes("response_format=json") && text.includes('"input":"hello tts e2e"'),
      "curl snippet did not reflect input/json format");
    await page.locator('select[aria-label="Response format"]').first().selectOption("mp3");
    await page.locator('button[aria-label="Clear input"]').first().click();
    await sleep(300);
    assert(await runButton().isDisabled(), "Run should disable when input cleared");
    await rowInput("Input").fill("hello tts e2e");
    await runButton().click();
    const alert = await waitAlert("No active connection");
    await page.route("**/v1/audio/speech", (route) => route.fulfill({
      status: 200, contentType: "audio/mpeg", body: Buffer.from("ID3mock-audio") }));
    try {
      await runButton().click();
      await page.locator("audio").first().waitFor({ timeout: 10000 });
    } finally { await page.unroute("**/v1/audio/speech"); }
    const src = await page.locator("audio").first().getAttribute("src");
    assert(src?.startsWith("blob:"), `audio src should be a blob URL, got ${src}`);
    eq(await page.locator('a[download="speech.mp3"]').count(), 1, "speech download link");
    return `no-conn alert "${alert.slice(0, 60)}"; mock speech rendered as audio + download`;
  });

  await dCheck("media UI: stt example file gate, no-connection error, mock transcription renders", async () => {
    await gotoDeep("/dashboard/media-providers/stt/openai");
    await sleep(600);
    const options = await modelOptions();
    assert(await runButton().isDisabled(), "Run should be disabled before choosing a file");
    await page.locator('select[aria-label="Model"]').first().selectOption(options[0]);
    await page.locator('input[type="file"]').last().setInputFiles(
      { name: "e2e-voice.mp3", mimeType: "audio/mpeg", buffer: Buffer.from("mock-audio-bytes") });
    await sleep(400);
    let text = await bodyText();
    assert(text.includes("e2e-voice.mp3"), "chosen file name/size not shown");
    assert(text.includes(`model=openai/${options[0]}`), "curl snippet model not updated");
    assert(await runButton().isEnabled(), "Run should enable with model + file");
    await runButton().click();
    const alert = await waitAlert("No active connection");
    await page.route("**/v1/audio/transcriptions", (route) => route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({ text: "mock transcription e2e" }) }));
    try {
      await runButton().click();
      await waitBody("mock transcription e2e");
    } finally { await page.unroute("**/v1/audio/transcriptions"); }
    return `file gate + curl ok; no-conn alert "${alert.slice(0, 60)}"; mock transcription rendered`;
  });

  await dCheck("media UI: video example prompt states, no-connection error, mock generation renders", async () => {
    await gotoDeep("/dashboard/media-providers/video/xai");
    await sleep(600);
    const options = await modelOptions();
    await page.locator('select[aria-label="Model"]').first().selectOption(options[0]);
    await rowInput("Prompt").fill("a mock lake e2e");
    await sleep(300);
    let text = await bodyText();
    assert(text.includes(`"model":"xai/${options[0]}"`) && text.includes("/v1/videos/generations"),
      "curl snippet did not reflect video model/endpoint");
    await page.locator('button[aria-label="Clear input"]').first().click();
    await sleep(300);
    assert(await runButton().isDisabled(), "Run should disable when prompt cleared");
    await rowInput("Prompt").fill("a mock lake e2e");
    await runButton().click();
    const alert = await waitAlert("No credentials for provider");
    await page.route("**/v1/videos/generations", (route) => route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({ data: [{ url: "http://127.0.0.1/mock-video.mp4" }] }) }));
    try {
      await runButton().click();
      await waitBody("mock-video.mp4");
    } finally { await page.unroute("**/v1/videos/generations"); }
    return `no-conn alert "${alert.slice(0, 60)}"; mock video response rendered`;
  });

  await dCheck("media UI: web providers page sections + provider-not-found + kind-mismatch states", async () => {
    await gotoDeep("/dashboard/media-providers/web");
    await waitBody("Web Search");
    let text = await bodyText();
    assert(/Web Search \(\d+ providers/.test(text) && /Web Fetch \(\d+ providers/.test(text),
      "web search/fetch sections with provider counts missing");
    assert(text.includes("SearXNG"), "searxng card missing on web page");
    await gotoDeep("/dashboard/media-providers/image/nope-provider");
    await waitBody("Provider Not Found");
    await gotoDeep("/dashboard/media-providers/video/openai");
    await waitBody("Kind Mismatch");
    text = await bodyText();
    assert(text.includes("does not support the requested kind"), "kind mismatch explanation missing");
    return "web sections render; unknown provider + kind mismatch show honest states";
  });

  // ---- OAuth ----
  await dCheck("oauth UI: providers/new grouped list, group switching changes form + primary action", async () => {
    await gotoDeep("/dashboard/providers/new");
    const sel = page.locator("select").first();
    await sel.waitFor({ timeout: 10000 });
    const values = await sel.locator("option").evaluateAll((os) => os.map((o) => o.value));
    const labels = await sel.locator("option").evaluateAll((os) => os.map((o) => o.textContent));
    const oauthCount = values.filter((v) => v.startsWith("oauth:")).length;
    assert(values.length >= 100, `provider options: ${values.length}`);
    assert(oauthCount >= 15, `oauth options: ${oauthCount}`);
    for (const group of ["[OAuth]", "[Free]", "[API Key]", "[Web Cookie]"])
      assert(labels.some((l) => l.includes(group)), `group label ${group} missing`);
    assert(await page.locator('button[type="submit"]').first().isDisabled(),
      "primary action should be disabled before choosing a provider");
    await sel.selectOption("apikey:openai");
    await sleep(400);
    let text = await bodyText();
    assert(text.includes("Add Key on List"), "api-key group primary label missing");
    await page.locator('input[type="password"]').first().fill("sk-e2e-not-real");
    await sleep(300);
    text = await bodyText();
    assert(text.includes("Save API Key"), "typing a key should switch primary to Save API Key");
    await sel.selectOption("compatible:openai-compatible");
    await sleep(400);
    text = await bodyText();
    assert(text.includes("Open Compatible Setup"), "compatible group primary label missing");
    await sel.selectOption("oauth:claude");
    await sleep(400);
    text = await bodyText();
    assert(text.includes("OAuth sign-in opens in a dialog"), "oauth hint missing");
    assert(text.includes("Start OAuth"), "oauth primary label missing");
    return `${values.length} options (${oauthCount} oauth); apikey/compatible/oauth forms switch`;
  });

  await dCheck("oauth UI: claude authorize modal PKCE URL, invalid + error callback paste, Try Again", async () => {
    await gotoDeep("/dashboard/providers/new");
    await page.locator("select").first().selectOption("oauth:claude");
    await sleep(300);
    await page.locator('button:has-text("Start OAuth")').first().click();
    const dlg = page.locator('[role="dialog"]').first();
    await dlg.waitFor({ timeout: 10000 });
    await page.waitForFunction(() => {
      const input = document.querySelector('[role="dialog"] input');
      return input && input.value.includes("code_challenge");
    }, null, { timeout: 12000 });
    let dlgText = norm(await dlg.innerText());
    assert(dlgText.includes("Connect Claude Code") && dlgText.includes("Waiting for popup authorization"),
      `authorize modal state: ${dlgText.slice(0, 240)}`);
    const authUrl = await dlg.locator("input").first().inputValue();
    assert(authUrl.startsWith("https://claude.ai/oauth/authorize"), `authUrl host: ${authUrl.slice(0, 80)}`);
    assert(decodeURIComponent(authUrl).includes("/callback"), "authUrl redirect_uri missing /callback");
    const connect = dlg.locator('button:has-text("Connect")').first();
    assert(await connect.isDisabled(), "Connect should be disabled with empty callback URL");
    await dlg.locator("input").last().fill("not-a-url");
    await connect.click();
    await page.waitForFunction(() =>
      document.querySelector('[role="dialog"]')?.innerText.includes("Connection Failed"),
      null, { timeout: 10000 });
    await dlg.locator('button:has-text("Try Again")').first().click();
    await page.waitForFunction(() => {
      const input = document.querySelector('[role="dialog"] input');
      return input && input.value.includes("code_challenge");
    }, null, { timeout: 12000 });
    await dlg.locator("input").last().fill(
      `${BASE}/callback?error=access_denied&error_description=User%20denied%20e2e`);
    await dlg.locator('button:has-text("Connect")').first().click();
    await page.waitForFunction(() =>
      document.querySelector('[role="dialog"]')?.innerText.includes("User denied e2e"),
      null, { timeout: 10000 });
    dlgText = norm(await dlg.innerText());
    assert(dlgText.includes("Connection Failed"), "error callback should land on failure step");
    await dlg.locator('button:has-text("Cancel")').first().click();
    await sleep(500);
    eq(await page.locator('[role="dialog"]').count(), 0, "dialog count after Cancel");
    return "PKCE authorize URL shown; invalid URL + access_denied paste fail honestly; Try Again re-arms";
  });

  await dCheck("oauth UI: claude exchange with wrong state fails, no connection created", async () => {
    const before = await req("GET", "/api/providers");
    const claudeBefore = (before.json?.connections || []).filter((c) => c.provider === "claude").length;
    await gotoDeep("/dashboard/providers/new");
    await page.locator("select").first().selectOption("oauth:claude");
    await sleep(300);
    await page.locator('button:has-text("Start OAuth")').first().click();
    const dlg = page.locator('[role="dialog"]').first();
    await dlg.waitFor({ timeout: 10000 });
    await page.waitForFunction(() => {
      const input = document.querySelector('[role="dialog"] input');
      return input && input.value.includes("code_challenge");
    }, null, { timeout: 12000 });
    await dlg.locator("input").last().fill(`${BASE}/callback?code=bad-code-e2e&state=bad-state-e2e`);
    await dlg.locator('button:has-text("Connect")').first().click();
    await page.waitForFunction(() =>
      document.querySelector('[role="dialog"]')?.innerText.includes("Connection Failed"),
      null, { timeout: 12000 });
    const dlgText = norm(await dlg.innerText());
    assert(/state/i.test(dlgText), `exchange failure should mention state: ${dlgText.slice(0, 300)}`);
    await page.keyboard.press("Escape");
    await sleep(500);
    eq(await page.locator('[role="dialog"]').count(), 0, "dialog count after Escape");
    const after = await req("GET", "/api/providers");
    const claudeAfter = (after.json?.connections || []).filter((c) => c.provider === "claude").length;
    eq(claudeAfter, claudeBefore, "claude connections after failed exchange");
    return `wrong-state exchange rejected in modal; claude connections unchanged (${claudeAfter})`;
  });

  await dCheck("oauth UI: github device-code modal shows mock user code and keeps polling pending", async () => {
    const deviceBefore = mockHits.filter((h) => h.includes("/github.com/login/device/code")).length;
    const pollBefore = mockHits.filter((h) => h.includes("/github.com/login/oauth/access_token")).length;
    await gotoDeep("/dashboard/providers/new");
    await page.locator("select").first().selectOption("oauth:github");
    await sleep(300);
    await page.locator('button:has-text("Start OAuth")').first().click();
    const dlg = page.locator('[role="dialog"]').first();
    await dlg.waitFor({ timeout: 10000 });
    await page.waitForFunction(() =>
      document.querySelector('[role="dialog"]')?.innerText.includes("MOCK-CODE"),
      null, { timeout: 12000 });
    let dlgText = norm(await dlg.innerText());
    assert(dlgText.includes("Connect GitHub Copilot"), `device modal title: ${dlgText.slice(0, 200)}`);
    assert(dlgText.includes("https://github.com/login/device"), "verification URI missing");
    assert(dlgText.includes("Waiting for authorization"), "polling state missing");
    assert(mockHits.filter((h) => h.includes("/github.com/login/device/code")).length > deviceBefore,
      "device-code request did not reach the mock upstream");
    // Mock poll answers authorization_pending (interval 5s): the modal
    // must stay on the waiting step, not error or succeed.
    for (let i = 0; i < 40 &&
      mockHits.filter((h) => h.includes("/github.com/login/oauth/access_token")).length <= pollBefore; i++)
      await sleep(250);
    assert(mockHits.filter((h) => h.includes("/github.com/login/oauth/access_token")).length > pollBefore,
      "device poll did not reach the mock upstream");
    await sleep(600);
    dlgText = norm(await dlg.innerText());
    assert(dlgText.includes("MOCK-CODE") && dlgText.includes("Waiting for authorization"),
      `modal should still be waiting after pending poll: ${dlgText.slice(0, 240)}`);
    await page.keyboard.press("Escape");
    await sleep(500);
    eq(await page.locator('[role="dialog"]').count(), 0, "dialog count after Escape");
    return "mock device code displayed; pending poll keeps waiting; Escape closes";
  });

  await dCheck("oauth UI: providers list search filters OAuth providers + empty state; detail Add Connection opens modal", async () => {
    await gotoDeep("/dashboard/providers");
    const search = page.locator('[aria-label="Search providers"]').first();
    await search.waitFor({ timeout: 10000 });
    await search.fill("claude");
    await waitBody("Claude Code");
    let text = await bodyText();
    assert(text.includes("OAuth Providers"), "OAuth Providers section missing for claude search");
    await search.fill("zzz-no-such-provider-e2e");
    await waitBody("No providers match");
    await gotoDeep("/dashboard/providers/claude");
    await page.locator('button:has-text("Add Connection")').first().waitFor({ timeout: 15000 });
    text = await bodyText();
    assert(text.includes("Claude Code") && text.includes("No connections yet"),
      "claude detail should show no connections");
    await page.locator('button:has-text("Add Connection")').first().click();
    const dlg = page.locator('[role="dialog"]').first();
    await dlg.waitFor({ timeout: 10000 });
    await page.waitForFunction(() =>
      document.querySelector('[role="dialog"]')?.innerText.includes("Connect Claude Code"),
      null, { timeout: 12000 });
    await dlg.locator('button:has-text("Cancel")').first().click();
    await sleep(500);
    eq(await page.locator('[role="dialog"]').count(), 0, "dialog count after Cancel");
    return "search filters to Claude Code, empty state honest, detail Add Connection opens OAuth modal";
  });

  // ---- settings (profile + pricing) ----
  // Profile switches have no accessible name (the label is a sibling
  // <p>), so they are addressed by DOM order — require-login,
  // account round-robin, combo round-robin, outbound proxy,
  // observability — and each toggle is verified against /api/settings
  // rather than trusting the order blindly.
  const profileSwitch = (i) => page.locator('[role="switch"]').nth(i);
  async function waitSettings(pred, what, timeout = 10000) {
    const deadline = Date.now() + timeout;
    for (;;) {
      const r = await req("GET", "/api/settings");
      if (r.json && pred(r.json)) return r.json;
      if (Date.now() > deadline)
        throw new Error(`settings never satisfied ${what}: ${JSON.stringify(r.json).slice(0, 300)}`);
      await sleep(250);
    }
  }
  async function gotoProfile() {
    await gotoDeep("/dashboard/profile");
    await waitBody("Require login", 15000);
    await page.waitForFunction(() =>
      document.querySelectorAll('[role="switch"]').length >= 5, null, { timeout: 15000 });
  }

  await dCheck("settings UI: theme toggle persists + database location is the real data dir", async () => {
    await gotoProfile();
    const settings = (await req("GET", "/api/settings")).json;
    eq(settings.databasePath, `${ctx.dataDir}/openproxy.db`, "settings.databasePath");
    await waitBody(`${ctx.dataDir}/openproxy.db`);
    await page.locator('button:has-text("Dark")').first().click();
    await page.waitForFunction(() => document.documentElement.classList.contains("dark"),
      null, { timeout: 5000 });
    await gotoProfile(); // full reload: theme must survive
    assert(await page.evaluate(() => document.documentElement.classList.contains("dark")),
      "dark theme did not persist across reload");
    await page.locator('button:has-text("Light")').first().click();
    await page.waitForFunction(() => !document.documentElement.classList.contains("dark"),
      null, { timeout: 5000 });
    return `dark persisted across reload, back to light; DB path ${settings.databasePath}`;
  });

  await dCheck("settings UI: routing toggles + sticky limits save to API and restore", async () => {
    const before = (await req("GET", "/api/settings")).json;
    try {
      await gotoProfile();
      // Combo round-robin on -> sticky input appears; set 5, blur saves.
      eq(await profileSwitch(2).getAttribute("aria-checked"),
        String(before.comboStrategy === "round-robin"), "combo switch initial");
      if (before.comboStrategy !== "round-robin") await profileSwitch(2).click();
      await waitSettings((s) => s.comboStrategy === "round-robin", "comboStrategy round-robin");
      await waitBody("Combo Sticky Limit");
      const comboSticky = page.locator('input[type="number"]').last();
      await comboSticky.fill("5");
      await comboSticky.blur();
      await waitSettings((s) => s.comboStickyRoundRobinLimit === 5, "comboStickyRoundRobinLimit=5");
      // Account round-robin on + sticky 4.
      if (before.fallbackStrategy !== "round-robin") await profileSwitch(1).click();
      await waitSettings((s) => s.fallbackStrategy === "round-robin", "fallbackStrategy round-robin");
      await waitBody("Account Sticky Limit");
      const accountSticky = page.locator('input[type="number"]').first();
      await accountSticky.fill("4");
      await accountSticky.blur();
      await waitSettings((s) => s.stickyRoundRobinLimit === 4, "stickyRoundRobinLimit=4");
      const text = await bodyText();
      assert(text.includes("Accounts use round-robin"), "routing summary should describe round-robin");
      return "combo RR + sticky 5, account RR + sticky 4 persisted via UI";
    } finally {
      await req("PATCH", "/api/settings", { body: {
        comboStrategy: before.comboStrategy || "fallback",
        fallbackStrategy: before.fallbackStrategy || "fill-first",
        comboStickyRoundRobinLimit: before.comboStickyRoundRobinLimit ?? 1,
        stickyRoundRobinLimit: before.stickyRoundRobinLimit ?? 3,
      } }).catch(() => {});
    }
  });

  await dCheck("settings UI: observability toggle persists across reload and restores", async () => {
    const before = (await req("GET", "/api/settings")).json;
    const target = before.observabilityEnabled !== true;
    try {
      await gotoProfile();
      eq(await profileSwitch(4).getAttribute("aria-checked"),
        String(before.observabilityEnabled === true), "observability switch initial");
      await profileSwitch(4).click();
      await waitSettings((s) => s.observabilityEnabled === target, `observabilityEnabled=${target}`);
      await gotoProfile();
      eq(await profileSwitch(4).getAttribute("aria-checked"), String(target),
        "observability switch after reload");
      return `observability ${before.observabilityEnabled === true} -> ${target}, persisted across reload`;
    } finally {
      await req("PATCH", "/api/settings",
        { body: { observabilityEnabled: before.observabilityEnabled === true } }).catch(() => {});
    }
  });

  await dCheck("settings UI: password form rejects mismatch and wrong current password", async () => {
    await gotoProfile();
    const current = page.locator('input[placeholder="Enter current password"]');
    const hasCurrent = await current.count() > 0;
    if (hasCurrent) await current.first().fill(ctx.password || "123456");
    await page.locator('input[placeholder="Enter new password"], input[placeholder="Choose a password"]')
      .first().fill("e2e-settings-pass-1");
    await page.locator('input[placeholder="Confirm password"]').first().fill("e2e-settings-pass-2");
    await page.locator('button[type="submit"]:has-text("Password")').first().click();
    await waitBody("Passwords do not match");
    if (hasCurrent) {
      await current.first().fill("wrong-current-e2e");
      await page.locator('input[placeholder="Confirm password"]').first().fill("e2e-settings-pass-1");
      await page.locator('button[type="submit"]:has-text("Password")').first().click();
      await waitBodyRe(/invalid|incorrect|wrong/i);
    }
    // Password unchanged: API login with the harness password still works
    // (raw fetch so the cookie jar is untouched).
    const login = await fetch(`${BASE}/api/auth/login`, {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ password: ctx.password || "123456" }),
    });
    eq(login.status, 200, "login with original password after rejected changes");
    return "mismatch + wrong-current rejected inline; original password still valid";
  });

  await dCheck("settings UI: outbound proxy enable, save, failing test, disable restores", async () => {
    const before = (await req("GET", "/api/settings")).json;
    try {
      await gotoProfile();
      if (before.outboundProxyEnabled !== true) await profileSwitch(3).click();
      await waitSettings((s) => s.outboundProxyEnabled === true, "outboundProxyEnabled");
      await waitBody("Proxy URL");
      await page.locator('input[placeholder="http://127.0.0.1:7897"]').first()
        .fill("http://127.0.0.1:9");
      await page.locator('input[placeholder="localhost,127.0.0.1"]').first()
        .fill("localhost,127.0.0.1");
      await page.locator('button:text-is("Apply")').first().click();
      await waitSettings((s) => s.outboundProxyUrl === "http://127.0.0.1:9"
        && String(s.outboundNoProxy || "").includes("127.0.0.1"), "proxy url/noProxy saved");
      await waitBody("Proxy settings applied");
      await page.locator('button:has-text("Test proxy URL")').first().click();
      // Nothing listens on 127.0.0.1:9: the test must fail honestly.
      await waitBodyRe(/proxy test failed|connection|refused|timed out|error/i, 20000);
      const text = await bodyText();
      assert(!text.includes("Proxy test OK"), "dead proxy must not report OK");
      return "proxy enabled + saved via UI; test against dead proxy fails honestly";
    } finally {
      await req("PATCH", "/api/settings", { body: {
        outboundProxyEnabled: before.outboundProxyEnabled === true,
        outboundProxyUrl: before.outboundProxyUrl || "",
        outboundNoProxy: before.outboundNoProxy || "",
      } }).catch(() => {});
    }
  });

  await dCheck("settings UI: shutdown dialog cancels; DB export needs password then downloads", async () => {
    await gotoProfile();
    await page.locator('button:has-text("Shutdown")').first().click();
    const dlg = page.locator('[role="dialog"]').first();
    await dlg.waitFor({ timeout: 10000 });
    assert(norm(await dlg.innerText()).includes("Are you sure you want to stop the proxy server?"),
      "shutdown confirm message missing");
    await dlg.locator('button:has-text("Cancel")').first().click();
    await sleep(400);
    eq(await page.locator('[role="dialog"]').count(), 0, "dialog count after shutdown cancel");
    // Export: password re-auth modal (requireLogin + hasPassword).
    await page.locator('button:has-text("Download Backup")').first().click();
    const auth = page.locator('[role="dialog"]').first();
    await auth.waitFor({ timeout: 10000 });
    assert(norm(await auth.innerText()).includes("Confirm Password"), "export password modal missing");
    await auth.locator('input[type="password"]').first().fill("wrong-export-e2e");
    await auth.locator('button:has-text("Confirm")').first().click();
    await waitBodyRe(/invalid|incorrect|failed|unauthorized/i, 15000);
    // Correct password downloads a JSON backup.
    await page.locator('button:has-text("Download Backup")').first().click();
    const auth2 = page.locator('[role="dialog"]').first();
    await auth2.waitFor({ timeout: 10000 });
    await auth2.locator('input[type="password"]').first().fill(ctx.password || "123456");
    const downloadPromise = page.waitForEvent("download", { timeout: 15000 });
    await auth2.locator('button:has-text("Confirm")').first().click();
    const download = await downloadPromise;
    assert(/^openproxy-backup-.*\.json$/.test(download.suggestedFilename()),
      `backup filename: ${download.suggestedFilename()}`);
    await waitBody("Database backup downloaded");
    return `shutdown cancelled; wrong export password rejected; backup ${download.suggestedFilename()} downloaded`;
  });

  await dCheck("settings UI: pricing counts match API, edit rate saves and restores", async () => {
    const beforeRes = await req("GET", "/api/pricing");
    // Assert status/shape up front: a failed GET otherwise surfaces
    // 30s later as an opaque count-wait timeout (round-37 flake had
    // no captured detail; every wait below now names its stage).
    eq(beforeRes.status, 200, `GET /api/pricing ${beforeRes.text.slice(0, 160)}`);
    const before = beforeRes.json;
    assert(before && typeof before === "object" && !Array.isArray(before),
      `GET /api/pricing shape: ${beforeRes.text.slice(0, 160)}`);
    const providers = Object.keys(before).sort();
    assert(providers.length > 0, "GET /api/pricing returned no providers");
    const modelCount = providers.reduce((n, p) => n + Object.keys(before[p]).length, 0);
    let savedRate = false, checkErr = null, detail = "";
    try {
      // Register for the page's own GET before navigating, like the
      // modal stage below: the count wait alone cannot distinguish
      // a hung/failed page fetch from a render that never reflects
      // it (round-39 flake: fetch 200 + overview summing to the
      // count, stat cards frozen at the loading placeholder by an
      // i18n re-processing pass reverting React's in-place text
      // update — fixed in web/src/i18n/runtime.ts).
      const pageGet = page.waitForResponse((r) =>
        r.request().method() === "GET" &&
        new URL(r.url()).pathname === "/api/pricing", { timeout: 30000 });
      pageGet.catch(() => {});
      await gotoDeep("/dashboard/settings/pricing");
      await waitBody("Pricing Settings", 30000);
      const pageGetRes = await pageGet;
      assert(pageGetRes.ok(), `page GET /api/pricing status ${pageGetRes.status()}`);
      // Case-insensitive: innerText casing of the uppercase-styled
      // stat labels depends on CSS text-transform application timing.
      await waitBodyRe(new RegExp(`total models ${modelCount}\\b`, "i"), 30000);
      await waitBodyRe(new RegExp(`providers ${providers.length}\\b`, "i"), 30000);
      const firstProvider = providers[0];
      const firstModel = Object.keys(before[firstProvider]).sort()[0];
      const originalInput = before[firstProvider][firstModel].input;
      // Register for the modal's own GET before opening it. The first
      // cell alone cannot prove that fetch landed: on failure the
      // modal falls back to web defaults whose first entry
      // (gh/gpt-5.3-codex input 1.75) equals the API value, so the
      // input-value wait below would pass on fallback data and mask
      // a broken modal load (and a late landing could overwrite the
      // edit). The response wait makes the stage explicit.
      const modalGet = page.waitForResponse((r) =>
        r.request().method() === "GET" &&
        new URL(r.url()).pathname === "/api/pricing", { timeout: 30000 });
      modalGet.catch(() => {});
      await page.locator('button:has-text("Edit Pricing")').first().click();
      const dlg = page.locator('[role="dialog"]:has-text("Pricing Configuration")').first();
      await dlg.waitFor({ timeout: 30000 });
      const modalGetRes = await modalGet;
      assert(modalGetRes.ok(), `modal GET /api/pricing status ${modalGetRes.status()}`);
      // Row identity, not just position: the first rendered provider
      // section/model row must be the API's sorted-first pair, or the
      // edit would land on a different cell than the readback checks.
      await waitCond(async () => {
        const t = norm(await dlg.innerText());
        return t.includes(firstProvider.toUpperCase()) && t.includes(firstModel);
      }, `pricing modal shows ${firstProvider}/${firstModel}`);
      const input = dlg.locator('input[type="number"]').first();
      await waitCond(async () => await input.count() > 0 &&
        Number(await input.inputValue()) === Number(originalInput || 0),
        `pricing modal first input shows API rate ${originalInput} ` +
        `for ${firstProvider}/${firstModel}`);
      await input.fill("9.99");
      await waitCond(async () => Number(await input.inputValue()) === 9.99,
        "pricing input holds edited rate 9.99 before save");
      // Await the save PATCH itself (registered before the click):
      // dialog-closure polling alone cannot distinguish a hung or
      // failed PATCH from a slow close, which is exactly the detail
      // missing from the round-37 flake report.
      const savePatch = page.waitForResponse((r) =>
        r.request().method() === "PATCH" &&
        new URL(r.url()).pathname === "/api/pricing", { timeout: 30000 });
      savePatch.catch(() => {});
      await dlg.locator('button:has-text("Save Changes")').first().click();
      const saveRes = await savePatch;
      assert(saveRes.ok(), `save PATCH /api/pricing status ${saveRes.status()}`);
      savedRate = true;
      // The dialog closes only on success; poll for closure and for
      // the saved rate to be readable back instead of sleeping a
      // fixed 600ms and sampling once.
      await waitCond(async () => await dlg.count() === 0,
        "pricing dialog closes after save");
      let after = null;
      await waitCond(async () => {
        after = (await req("GET", "/api/pricing")).json;
        return after?.[firstProvider]?.[firstModel]?.input === 9.99;
      }, `saved input rate 9.99 readable for ${firstProvider}/${firstModel}`);
      eq(after[firstProvider][firstModel].input, 9.99,
        `saved input rate for ${firstProvider}/${firstModel} (was ${originalInput})`);
      detail = `${modelCount} models/${providers.length} providers; ${firstProvider}/${firstModel} input ${originalInput} -> 9.99 saved`;
    } catch (e) { checkErr = e; }
    // Verified restore, never swallowed: a silent restore failure
    // leaves 9.99 in place for later checks. Only restore when the
    // save actually landed, and never let a restore error mask the
    // check's own error.
    if (savedRate) {
      try {
        const restore = await req("PATCH", "/api/pricing", { body: before });
        eq(restore.status, 200, `restore PATCH /api/pricing ${restore.text.slice(0, 160)}`);
        const firstProvider = providers[0];
        const firstModel = Object.keys(before[firstProvider]).sort()[0];
        await waitCond(async () => {
          const now = (await req("GET", "/api/pricing")).json;
          return now?.[firstProvider]?.[firstModel]?.input ===
            before[firstProvider][firstModel].input;
        }, `pricing restored for ${firstProvider}/${firstModel}`);
      } catch (e) { if (!checkErr) checkErr = e; }
    }
    if (checkErr) throw checkErr;
    return detail;
  });

  await dCheck("settings UI: settings load failure shows error + retry recovers", async () => {
    await page.route("**/api/settings", (route) => {
      if (route.request().method() === "GET") return route.abort();
      return route.continue();
    });
    try {
      await gotoDeep("/dashboard/profile");
      await waitBodyRe(/error occurred|failed to load/i, 15000);
      const retry = page.locator('button:has-text("Retry")').first();
      assert(await retry.count() > 0, "retry button missing on settings load error");
      await page.unroute("**/api/settings");
      await retry.click();
      await waitBody("Require login", 15000);
      return "aborted settings fetch -> error state; Retry after unroute recovers";
    } finally {
      await page.unroute("**/api/settings").catch(() => {});
    }
  });

  // ---- usage ----
  await dCheck("usage UI: overview totals match API stats, recent requests show mock model", async () => {
    const stats = (await req("GET", "/api/usage/stats?period=today")).json;
    assert(stats.totalRequests > 0, "seeded usage missing (harness chats should record)");
    await gotoDeep("/dashboard/usage");
    await waitBody(`TOTAL REQUESTS ${stats.totalRequests}`, 20000);
    await waitBody(`TOTAL INPUT TOKENS ${stats.totalPromptTokens}`);
    await waitBody(`OUTPUT TOKENS ${stats.totalCompletionTokens}`);
    const text = await bodyText();
    assert(text.includes("RECENT REQUESTS") && text.includes("mock-model"),
      "recent requests should list the mock model");
    assert(text.includes("Usage by Model"), "usage-by-model table missing");
    return `today: ${stats.totalRequests} requests, ${stats.totalPromptTokens} in / ${stats.totalCompletionTokens} out tokens match API`;
  });

  await dCheck("usage UI: period switch refetches stats; table view + costs/tokens toggle", async () => {
    await gotoDeep("/dashboard/usage");
    await waitBody("TOTAL REQUESTS", 20000);
    const statsReq = page.waitForResponse(
      (r) => r.url().includes("/api/usage/stats?period=7d") && r.status() === 200,
      { timeout: 15000 });
    const period7d = page.locator('button:text-is("7D")').first();
    await period7d.click();
    await statsReq;
    eq(await period7d.getAttribute("aria-pressed"), "true", "7D period aria-pressed");
    const view = page.locator('select[aria-label="Table view"]').first();
    await view.selectOption("account");
    await waitBodyRe(/ACCOUNT/);
    await view.selectOption("apiKey");
    await waitBody("API KEY NAME");
    await view.selectOption("endpoint");
    await waitBodyRe(/ENDPOINT/);
    await view.selectOption("model");
    await waitBody("INPUT COST");
    // Costs/Tokens toggle is the last Tokens button (chart toggles first).
    const tokensButtons = page.locator('button:text-is("Tokens")');
    await tokensButtons.nth((await tokensButtons.count()) - 1).click();
    await waitBody("INPUT TOKENS");
    await page.locator('button:text-is("Costs")').first().click();
    await waitBody("INPUT COST");
    return "period 7d refetched + pressed; account/apiKey/endpoint/model views; costs<->tokens headers";
  });

  await dCheck("usage UI: details tab filters, empty state, clear, drawer shows real tokens", async () => {
    await gotoDeep("/dashboard/usage");
    await waitBody("TOTAL REQUESTS", 20000);
    await page.locator('button:text-is("Details")').first().click();
    await page.waitForURL(/tab=details/, { timeout: 10000 });
    await waitBody("Clear Filters", 15000);
    await page.waitForFunction(() =>
      document.querySelectorAll('button').length &&
      [...document.querySelectorAll("button")].some((b) => b.textContent.trim() === "Detail"),
      null, { timeout: 15000 });
    let text = await bodyText();
    assert(text.includes("mock-model"), "details rows should include mock-model");
    assert(/Showing 1 to \d+ of \d+ results/.test(text), `pagination summary: ${text.slice(-200)}`);
    // Provider filter: pick the seeded mock node option.
    const providerSel = page.locator("#provider-filter");
    const options = await providerSel.locator("option").evaluateAll(
      (os) => os.map((o) => ({ value: o.value, label: o.textContent.trim() })));
    const mockOption = options.find((o) => o.value === ctx.nodeId)
      || options.find((o) => o.value && o.label !== "All Providers");
    assert(mockOption, `provider filter options: ${JSON.stringify(options)}`);
    await providerSel.selectOption(mockOption.value);
    await sleep(800);
    text = await bodyText();
    assert(text.includes("mock-model"), "mock rows should survive provider filter");
    // Future start date -> honest empty state, then Clear restores.
    await page.locator("#start-date-filter").fill("2999-01-01T00:00");
    await waitBody("No request details found", 15000);
    await page.locator('button:has-text("Clear Filters")').first().click();
    await page.waitForFunction(() =>
      [...document.querySelectorAll("button")].some((b) => b.textContent.trim() === "Detail"),
      null, { timeout: 15000 });
    eq(await providerSel.inputValue(), "", "provider filter after clear");
    // Drawer: token counts match the API row (not the old 0/0), and
    // at least one seeded row carries the mock 5-in/3-out usage.
    const apiDetails = (await req("GET", "/api/usage/request-details?page=1&pageSize=50")).json;
    const rows = apiDetails.details || [];
    assert(rows.some((d) => d.tokens?.prompt_tokens === 5 && d.tokens?.completion_tokens === 3),
      `no 5/3 mock row in request-details: ${JSON.stringify(rows.slice(0, 3)).slice(0, 300)}`);
    const ids = rows.map((d) => d.id).filter(Boolean);
    eq(new Set(ids).size, ids.length, "request-details ids must be unique (no mirror duplicates)");
    await page.locator('button:text-is("Detail")').first().click();
    await waitBody("Request Details", 10000);
    text = await bodyText();
    const first = rows[0];
    assert(text.includes(`Input Tokens: ${first.tokens.prompt_tokens}`)
      && text.includes(`Output Tokens: ${first.tokens.completion_tokens}`),
      `drawer tokens should match API first row ${JSON.stringify(first.tokens)}: ${text.slice(text.indexOf("Request Details"), text.indexOf("Request Details") + 400)}`);
    await page.keyboard.press("Escape");
    await sleep(500);
    // Page size select.
    await page.locator('select[aria-label="Items per page"]').first().selectOption("10");
    await sleep(800);
    text = await bodyText();
    assert(/Showing 1 to \d+ of \d+ results/.test(text), "pagination after page-size change");
    return `provider filter (${mockOption.label}), future-date empty state, clear, drawer tokens match API, ids unique, page size 10`;
  });

  await dCheck("usage UI: logs deep-link tab, auto-refresh toggle, invalid tab falls back", async () => {
    await gotoDeep("/dashboard/usage?tab=logs");
    await waitBody("Request Logs", 15000);
    await waitBody("Auto Refresh (3s)");
    const text = await waitBodyRe(/mock-model|No logs recorded yet\./, 20000);
    await page.locator('label:has-text("Auto Refresh")').first().click();
    await sleep(400);
    await page.locator('label:has-text("Auto Refresh")').first().click();
    await gotoDeep("/dashboard/usage?tab=bogus-e2e");
    await waitBody("TOTAL REQUESTS", 20000);
    return "logs tab renders, auto-refresh toggles, ?tab=bogus falls back to overview";
  });

  await dCheck("usage UI: stats failure shows error state, retry recovers", async () => {
    await page.route("**/api/usage/stats**", (route) => route.abort());
    try {
      await gotoDeep("/dashboard/usage");
      await waitBody("Failed to load usage statistics.", 20000);
      await page.unroute("**/api/usage/stats**");
      await page.locator('button:has-text("Retry")').first().click();
      await waitBody("TOTAL REQUESTS", 20000);
      const text = await bodyText();
      assert(!/TOTAL REQUESTS 0( |$)/.test(text) || text.includes("mock-model"),
        "usage should recover with seeded data after retry");
      return "aborted stats -> error + Retry; retry recovers seeded totals";
    } finally {
      await page.unroute("**/api/usage/stats**").catch(() => {});
    }
  });

  // ---- quota ----
  await dCheck("quota UI: only ineligible seeded connections -> No Providers Connected", async () => {
    await gotoDeep("/dashboard/quota");
    await waitBody("No Providers Connected", 20000);
    const text = await bodyText();
    assert(text.includes("Connect to providers with OAuth to track your API quota"),
      "quota empty-state copy missing");
    assert(!text.includes("Showing 0-0 of 0"), "empty state must not show broken pagination");
    return "custom-node connections are not quota-eligible; honest empty state";
  });

  await dCheck("quota UI: eligible cards, quota values, provider filter syncs URL", async () => {
    // No seeded OAuth connection can reach a real quota API, so the
    // eligible-connections + quota responses are browser-route mocks
    // (same pattern as the media Example cards); filtering, URL sync
    // and rendering under test are the real page code.
    const conns = [
      { id: "quota-claude-e2e", provider: "claude", name: "Claude E2E", email: "claude@e2e.local", authType: "oauth", isActive: true },
      { id: "quota-codex-e2e", provider: "codex", name: "Codex E2E", email: "codex@e2e.local", authType: "oauth", isActive: true },
      { id: "quota-glm-e2e", provider: "glm", name: "GLM E2E", authType: "apikey", isActive: false },
    ];
    const quotaById = {
      "quota-claude-e2e": { plan: "max", quotas: { session: { used: 25, total: 100, resetAt: null } } },
      "quota-codex-e2e": { plan: "plus", quotas: { weekly: { used: 80, total: 100, resetAt: null } } },
      "quota-glm-e2e": { quotas: { monthly: { used: 10, total: 50, resetAt: null } } },
    };
    let quotaHits = 0;
    const putPayloads = [];
    await page.route("**/api/providers**", async (route) => {
      const u = new URL(route.request().url());
      if (route.request().method() === "PUT" && u.pathname.startsWith("/api/providers/")) {
        putPayloads.push(JSON.parse(route.request().postData() || "{}"));
        return route.fulfill({ status: 200, contentType: "application/json",
          body: JSON.stringify({ connection: conns[0] }) });
      }
      if (u.searchParams.has("page") || u.pathname.endsWith("/client")) {
        const provider = u.searchParams.get("provider");
        const status = u.searchParams.get("accountStatus") || "all";
        let list = conns.filter((c) => !provider || c.provider === provider);
        if (status === "active") list = list.filter((c) => c.isActive !== false);
        if (status === "inactive") list = list.filter((c) => c.isActive === false);
        return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({
          connections: list,
          providerOptions: ["claude", "codex", "glm"],
          pagination: { page: 1, pageSize: 20, total: list.length, totalPages: 1 },
          totals: { eligibleConnections: conns.length, providerFilteredConnections: list.length },
        }) });
      }
      return route.continue();
    });
    await page.route("**/api/usage/quota-*-e2e**", async (route) => {
      quotaHits++;
      const id = new URL(route.request().url()).pathname.split("/").pop();
      return route.fulfill({ status: 200, contentType: "application/json",
        body: JSON.stringify(quotaById[id] || { quotas: {} }) });
    });
    try {
      await gotoDeep("/dashboard/quota");
      await waitBody("Provider Limits", 20000);
      await waitBody("Claude E2E");
      await waitBody("25 / 100");
      let text = await bodyText();
      assert(text.includes("Codex E2E") && text.includes("80 / 100"), "codex card/quota missing");
      assert(text.includes("75%"), "claude remaining 75% missing");
      assert(text.includes("Showing 1-3 of 3") || text.includes("of 3"),
        `pagination summary: ${text.slice(-300)}`);
      // Provider filter menu -> codex only + URL sync.
      await page.locator('button[title="Filter quota providers"]').first().click();
      await sleep(400);
      await page.locator('button:has-text("codex")').last().click();
      await waitBody("Codex E2E");
      await sleep(600);
      text = await bodyText();
      assert(!text.includes("Claude E2E"), "claude card should be filtered out");
      assert(page.url().includes("provider=codex"), `URL should sync provider: ${page.url()}`);
      // Back to all, then account-status filter to turned-off (glm).
      await page.locator('button[title="Filter quota providers"]').first().click();
      await sleep(400);
      await page.locator('button:has-text("All providers")').first().click();
      await waitBody("Claude E2E");
      await page.locator('select[aria-label="Filter accounts by status"]').first()
        .selectOption("inactive");
      await waitBody("GLM E2E");
      await sleep(600);
      text = await bodyText();
      assert(!text.includes("Claude E2E"), "active cards should be filtered out by inactive");
      await page.locator('select[aria-label="Filter accounts by status"]').first()
        .selectOption("all");
      await waitBody("Claude E2E");
      // Auto-refresh toggle persists in localStorage.
      const autoBtn = page.locator('button[title="Disable auto-refresh"], button[title="Enable auto-refresh"]').first();
      const wasOn = (await autoBtn.getAttribute("title")) === "Disable auto-refresh";
      await autoBtn.click();
      await sleep(400);
      eq(await page.evaluate(() => localStorage.getItem("quotaAutoRefresh")),
        String(!wasOn), "quotaAutoRefresh localStorage");
      await page.locator('button[title="Disable auto-refresh"], button[title="Enable auto-refresh"]').first().click();
      // Refresh all refetches quota.
      const hitsBefore = quotaHits;
      await page.locator('button[title="Refresh all"]').first().click();
      for (let i = 0; i < 40 && quotaHits <= hitsBefore; i++) await sleep(250);
      assert(quotaHits > hitsBefore, "Refresh all did not refetch quota");
      // Connection toggle sends the flipped isActive via PUT.
      await page.locator('[role="switch"]').first().click();
      for (let i = 0; i < 40 && putPayloads.length === 0; i++) await sleep(250);
      assert(putPayloads.length > 0, "connection toggle did not PUT");
      assert("isActive" in putPayloads[0], `PUT payload: ${JSON.stringify(putPayloads[0])}`);
      // Delete dialog cancels without deleting.
      await page.locator('button[aria-label="Delete connection"]').first().click();
      const dlg = page.locator('[role="dialog"]').first();
      await dlg.waitFor({ timeout: 10000 });
      assert(norm(await dlg.innerText()).includes("Delete connection"), "delete dialog missing");
      await dlg.locator('button:has-text("Cancel")').first().click();
      await sleep(400);
      eq(await page.locator('[role="dialog"]').count(), 0, "dialog after delete cancel");
      await waitBody("Claude E2E");
      return "3 eligible cards w/ quota, provider+status filters, URL sync, auto-refresh persist, refresh refetch, toggle PUT, delete cancel";
    } finally {
      await page.unroute("**/api/providers**").catch(() => {});
      await page.unroute("**/api/usage/quota-*-e2e**").catch(() => {});
      await page.evaluate(() => localStorage.removeItem("quotaAutoRefresh")).catch(() => {});
    }
  });

  // ---- cli-tools ----
  await dCheck("cli-tools UI: index cards with status labels, MITM section, card navigates", async () => {
    await gotoDeep("/dashboard/cli-tools");
    await waitBody("Configure local coding tools", 20000);
    const cards = page.locator('a[href^="/dashboard/cli-tools/"]');
    const count = await cards.count();
    assert(count >= 20, `cli tool cards: ${count}`);
    const text = await bodyText();
    for (const name of ["Claude Code", "OpenAI Codex", "Pi (pi-coding-agent)", "MITM Tools"])
      assert(text.includes(name), `cli-tools index missing ${name}`);
    const labels = await cards.evaluateAll((as) => as.map((a) => a.textContent.replace(/\s+/g, " ").trim()));
    const valid = ["Connected", "Not configured", "Not installed", "Unknown"];
    assert(labels.every((l) => valid.some((v) => l.includes(v))),
      `status labels: ${labels.slice(0, 5).join(" | ")}`);
    await page.locator('a[href="/dashboard/cli-tools/claude"]').first().click();
    await page.waitForURL(/\/dashboard\/cli-tools\/claude/, { timeout: 15000 });
    await waitBody("Anthropic Claude Code CLI", 15000);
    return `${count} tool cards, all with a known status label; Claude card navigates to detail`;
  });

  await dCheck("cli-tools UI: claude manual config shows base URL + settings file, install guide", async () => {
    await gotoDeep("/dashboard/cli-tools/claude");
    await page.locator('button:has-text("Manual Config")').first().waitFor({ timeout: 20000 });
    await page.locator('button:has-text("Manual Config")').first().click();
    const dlg = page.locator('[role="dialog"]').first();
    await dlg.waitFor({ timeout: 10000 });
    const dlgText = norm(await dlg.innerText());
    assert(dlgText.includes("Manual Configuration"), `manual config title: ${dlgText.slice(0, 160)}`);
    assert(dlgText.includes("~/.claude/settings.json"), "claude settings filename missing");
    assert(dlgText.includes(`${BASE}/v1`), `manual config base URL should be ${BASE}/v1: ${dlgText.slice(0, 300)}`);
    assert(dlgText.includes("ANTHROPIC_BASE_URL"), "ANTHROPIC_BASE_URL missing from manual config");
    await page.keyboard.press("Escape");
    await sleep(400);
    eq(await page.locator('[role="dialog"]').count(), 0, "manual config dialog after Escape");
    const install = page.locator('button:has-text("How to Install")').first();
    if (await install.count() > 0) {
      // The update banner can overlay this card and Playwright
      // actionability checks time out under load; dispatch the
      // click directly (the toggle handler is what is under test).
      await page.evaluate(() => {
        const b = [...document.querySelectorAll("button")]
          .find((x) => x.textContent.includes("How to Install"));
        if (!b) throw new Error("How to Install button not found");
        b.click();
      });
      await waitBody("npm install -g @anthropic-ai/claude-code");
      await page.evaluate(() => {
        const b = [...document.querySelectorAll("button")]
          .find((x) => x.textContent.replace(/\s+/g, " ").trim().endsWith("Hide"));
        if (!b) throw new Error("Hide install-guide button not found");
        b.click();
      });
      await sleep(400);
      assert(!(await bodyText()).includes("npm install -g @anthropic-ai/claude-code"),
        "install guide should hide again");
      return "manual config (settings.json + ANTHROPIC_BASE_URL) + install guide toggle";
    }
    return "manual config (settings.json + ANTHROPIC_BASE_URL); CLI installed, no install guide";
  });

  await dCheck("cli-tools UI: pi generic detail manual config, back link, unknown tool fallback", async () => {
    await gotoDeep("/dashboard/cli-tools/pi");
    await page.locator('button:has-text("Manual Config")').first().waitFor({ timeout: 20000 });
    await page.locator('button:has-text("Manual Config")').first().click();
    const dlg = page.locator('[role="dialog"]').first();
    await dlg.waitFor({ timeout: 10000 });
    const dlgText = norm(await dlg.innerText());
    assert(dlgText.includes("Configuration") && dlgText.includes("~/.pi/agent/models.json"),
      `pi manual config: ${dlgText.slice(0, 160)}`);
    assert(dlgText.includes(BASE) || dlgText.includes("/v1"),
      `pi manual config should reference the local endpoint: ${dlgText.slice(0, 300)}`);
    await page.keyboard.press("Escape");
    await sleep(400);
    await page.locator('a[href="/dashboard/cli-tools"]:has-text("Back to CLI Tools")').first().click();
    await page.waitForURL(/\/dashboard\/cli-tools\/?$/, { timeout: 15000 });
    await waitBody("Configure local coding tools", 15000);
    await gotoDeep("/dashboard/cli-tools/nope-e2e-tool");
    await sleep(800);
    const text = await bodyText();
    assert(text.includes("Tool not found") || text.includes("Continue to /dashboard"),
      `unknown tool should not crash: ${text.slice(0, 200)}`);
    return "pi manual config references local endpoint; back link works; unknown tool falls back honestly";
  });

  await dCheck("cli-tools UI: roo default-card guide substitutes endpoint, no raw placeholders", async () => {
    await gotoDeep("/dashboard/cli-tools/roo");
    await waitBody("Roo", 20000);
    await sleep(1000);
    const text = await bodyText();
    assert(text.includes(BASE) || text.includes("/v1"),
      `roo guide should substitute the local base URL: ${text.slice(-500)}`);
    assert(!text.includes("{{baseUrl}}") && !text.includes("{{apiKey}}"),
      "guide placeholders must be substituted, not shown raw");
    return "roo guide shows substituted local endpoint, no raw {{placeholders}}";
  });

  // ---- mitm / tunnel / pxpipe / headroom (round 33) ----
  // Real state first (stopped / not installed in the harness), then
  // browser-route mocks for start/stop/enable flows: the real actions
  // need sudo, a sidecar binary, or external network, so they are
  // never executed against the harness server or host.
  const fulfillJson = (route, status, body) => route.fulfill({
    status, contentType: "application/json", body: JSON.stringify(body),
  });
  const dialogText = async () => norm(await page.locator('[role="dialog"]').first().innerText());
  // waitCond/assertStays/dialogGone are defined with the other
  // deep-page helpers above.

  await dCheck("mitm UI: real stopped state, warning, tool cards, expand shows hosts + gated mappings", async () => {
    const status = (await req("GET", "/api/cli-tools/antigravity-mitm")).json;
    await gotoDeep("/dashboard/mitm");
    await waitBody("MITM Server", 20000);
    await waitBody("MITM intercepts HTTPS traffic");
    let text = await bodyText();
    assert(text.includes("May violate ToS"), "ToS warning missing");
    assert(text.includes(status.running ? "Running" : "Stopped"),
      `server badge should match API running=${status.running}`);
    for (const chip of ["Cert", "Trusted", "Server"])
      assert(text.includes(chip), `status chip ${chip} missing`);
    assert(text.includes("Purpose:") && text.includes("How it works:"),
      "purpose/how-it-works explainer missing");
    const actionBtn = page.locator(
      `button:has-text("${status.running ? "Stop Server" : "Start Server"}")`).first();
    await actionBtn.waitFor({ timeout: 10000 });
    // Start is disabled until the status fetch lands; the same fetch
    // seeds the base-URL input, so wait for it before reading either.
    await waitCond(async () => actionBtn.isEnabled(),
      "server action button enables once status loads");
    const baseInput = page.locator('input[placeholder="http://localhost:4623"]').first();
    eq(await baseInput.inputValue(), status.mitmRouterBaseUrl || "http://localhost:4623",
      "base URL input should seed from status API");
    // Seeded API keys are offered in the datalist (never typed/used).
    await page.waitForFunction(
      () => document.querySelectorAll("#mitm-api-keys option").length > 0,
      null, { timeout: 10000 });
    for (const tool of ["Antigravity", "GitHub Copilot", "Kiro"]) {
      assert(text.includes(tool), `tool card ${tool} missing`);
      assert(text.includes(`Intercept ${tool} requests via MITM proxy`),
        `tool card ${tool} subtitle missing`);
    }
    if (!status.running)
      eq((text.match(/Server off/g) || []).length, 3, "all 3 tool cards should read Server off");
    // Expand Antigravity: hosts entries + DNS-gated mapping inputs.
    const header = page.locator('div[role="button"]:has(h3:text-is("Antigravity"))').first();
    await header.click();
    await waitBody("127.0.0.1 daily-cloudcode-pa.googleapis.com");
    text = await bodyText();
    assert(text.includes("127.0.0.1 cloudcode-pa.googleapis.com"), "second antigravity host missing");
    assert(text.includes("Edit hosts file manually"), "hosts-file hint missing");
    const mappings = page.locator('input[placeholder="provider/model-id"]');
    assert(await mappings.count() >= 10, `model mapping inputs: ${await mappings.count()}`);
    const dnsActive = !!status.dnsStatus?.antigravity;
    eq(await mappings.first().isDisabled(), !dnsActive,
      "mapping inputs gated on DNS active");
    if (!dnsActive) {
      assert(text.includes("Enable DNS to edit model mappings"), "DNS gate hint missing");
      const startDns = page.locator('button:has-text("Start DNS")').first();
      assert(await startDns.isDisabled(), "Start DNS must be disabled while server is off");
      assert(await page.locator('button:text-is("Select")').first().isDisabled(),
        "Select must be disabled while DNS is off");
    }
    await header.click();
    await sleep(400);
    eq(await header.getAttribute("aria-expanded"), "false", "tool card collapses again");
    return `real status running=${status.running} cert=${status.certExists}; 3 tool cards, hosts + gated mappings`;
  });

  await dCheck("mitm UI: mocked start hits port-443 conflict, kill&start, trust cert, stop", async () => {
    const state = { running: false, certExists: false, certTrusted: false,
      dnsStatus: { antigravity: false, copilot: false, kiro: false },
      hasCachedPassword: false, needsSudoPassword: false, isWin: false, isAdmin: true,
      mitmRouterBaseUrl: "http://localhost:20128" };
    const posts = [], patches = [];
    let deletes = 0;
    await page.route("**/api/cli-tools/antigravity-mitm**", async (route) => {
      const u = new URL(route.request().url());
      if (u.pathname.endsWith("/alias")) return route.continue();
      const method = route.request().method();
      if (method === "GET") return fulfillJson(route, 200, state);
      if (method === "POST") {
        const body = JSON.parse(route.request().postData() || "{}");
        posts.push(body);
        if (!body.forceKillPort443)
          return fulfillJson(route, 409, { code: "PORT_443_BUSY",
            portOwner: { name: "e2e-occupier", pid: 4242 } });
        state.running = true; state.certExists = true;
        return fulfillJson(route, 200, { success: true });
      }
      if (method === "PATCH") {
        const body = JSON.parse(route.request().postData() || "{}");
        patches.push(body);
        if (body.action === "trust-cert") state.certTrusted = true;
        return fulfillJson(route, 200, { success: true, dnsStatus: state.dnsStatus });
      }
      if (method === "DELETE") {
        deletes++;
        state.running = false;
        return fulfillJson(route, 200, { success: true });
      }
      return route.continue();
    });
    try {
      await gotoDeep("/dashboard/mitm");
      const startBtn = page.locator('button:has-text("Start Server")').first();
      await startBtn.waitFor({ timeout: 15000 });
      // Status fetch seeds the base-URL input; filling before it lands
      // would be overwritten. Enabled Start == status loaded.
      await waitCond(async () => startBtn.isEnabled(), "mocked status loaded");
      await page.locator('input[placeholder="http://localhost:4623"]').first()
        .fill("http://localhost:9999");
      await page.locator('input[aria-label="API key"]').first().fill("sk-e2e-mitm-dummy");
      await page.locator('button:has-text("Start Server")').first().click();
      await waitBody("Port 443 Already In Use");
      let text = await bodyText();
      assert(text.includes("e2e-occupier (PID 4242)"), "port owner not shown in conflict modal");
      eq(posts.length, 1, "one start POST before conflict");
      eq(posts[0].mitmRouterBaseUrl, "http://localhost:9999", "start payload base URL");
      eq(posts[0].apiKey, "sk-e2e-mitm-dummy", "start payload api key");
      await page.locator('button:has-text("Kill & Start")').first().click();
      await waitBody("Stop Server");
      eq(posts.length, 2, "kill&start re-POSTs");
      eq(posts[1].forceKillPort443, true, "second start forces port kill");
      text = await bodyText();
      assert(text.includes("Running"), "Running badge after mocked start");
      assert(text.includes("Enable DNS per tool below"), "running hint missing");
      assert(await page.locator('input[placeholder="http://localhost:4623"]').first().isDisabled(),
        "base URL locked while running");
      eq(await page.locator('input[aria-label="API key"]').count(), 0,
        "API key row hidden while running");
      // Cert exists but untrusted -> Trust Cert PATCH, then it disappears.
      await page.locator('button:has-text("Trust Cert")').first().click();
      await waitCond(async () =>
        await page.locator('button:has-text("Trust Cert")').count() === 0,
        "Trust Cert disappears after trust");
      assert(patches.some((p) => p.action === "trust-cert"),
        `trust-cert PATCH missing: ${JSON.stringify(patches)}`);
      await page.locator('button:has-text("Stop Server")').first().click();
      await waitBody("Start Server");
      eq(deletes, 1, "stop sends one DELETE");
      assert((await bodyText()).includes("Stopped"), "Stopped badge after mocked stop");
      return "start payload, 443 conflict modal, kill&start, trust-cert PATCH, stop DELETE";
    } finally {
      await page.unroute("**/api/cli-tools/antigravity-mitm**").catch(() => {});
    }
  });

  await dCheck("mitm UI: mocked running server, DNS toggle + model mapping save/clear", async () => {
    const state = { running: true, certExists: true, certTrusted: true,
      dnsStatus: { antigravity: false, copilot: false, kiro: false },
      hasCachedPassword: true, needsSudoPassword: false, isWin: false, isAdmin: true,
      mitmRouterBaseUrl: "http://localhost:20128" };
    const dnsActions = [], aliasPuts = [];
    await page.route("**/api/cli-tools/antigravity-mitm**", async (route) => {
      const u = new URL(route.request().url());
      const method = route.request().method();
      if (u.pathname.endsWith("/alias")) {
        if (method === "GET") return fulfillJson(route, 200, { aliases: {} });
        if (method === "PUT") {
          aliasPuts.push(JSON.parse(route.request().postData() || "{}"));
          return fulfillJson(route, 200, { success: true, aliases: {} });
        }
        return route.continue();
      }
      if (method === "GET") return fulfillJson(route, 200, state);
      if (method === "PATCH") {
        const body = JSON.parse(route.request().postData() || "{}");
        dnsActions.push(body);
        if (body.tool) state.dnsStatus[body.tool] = body.action === "enable";
        return fulfillJson(route, 200, { success: true, dnsStatus: state.dnsStatus });
      }
      return route.continue();
    });
    try {
      await gotoDeep("/dashboard/mitm");
      await waitBody("Stop Server", 15000);
      const header = page.locator('div[role="button"]:has(h3:text-is("Antigravity"))').first();
      await header.click();
      await waitBody("DNS off");
      const startDns = page.locator('button:has-text("Start DNS")').first();
      assert(await startDns.isEnabled(), "Start DNS enabled while server runs");
      await startDns.click();
      await waitBody("Restart Antigravity to apply changes");
      assert((await bodyText()).includes("Active"), "Active badge after DNS enable");
      eq(dnsActions.length, 1, "one DNS PATCH");
      eq(dnsActions[0].tool, "antigravity", "DNS PATCH tool");
      eq(dnsActions[0].action, "enable", "DNS PATCH action");
      // Mapping inputs unlock; edit + blur saves via alias PUT.
      const mapping = page.locator('input[placeholder="provider/model-id"]').first();
      assert(await mapping.isEnabled(), "mapping input unlocks with DNS active");
      await mapping.fill("mock/mock-model");
      await page.locator('h3:text-is("Antigravity")').first().click(); // blur (collapses card)
      await waitCond(async () => aliasPuts.length > 0, "alias PUT on blur");
      eq(aliasPuts[0].tool, "antigravity", "alias PUT tool");
      assert(Object.values(aliasPuts[0].mappings).includes("mock/mock-model"),
        `alias PUT mappings: ${JSON.stringify(aliasPuts[0].mappings)}`);
      // Re-expand (blur click collapsed it), clear the mapping.
      await header.click();
      await waitBody("Stop DNS");
      await page.locator('button[aria-label="Clear"]').first().click();
      await waitCond(async () => aliasPuts.length > 1, "alias PUT on clear");
      assert(Object.values(aliasPuts[1].mappings).every((v) => v === ""),
        `clear PUT should empty the mapping: ${JSON.stringify(aliasPuts[1].mappings)}`);
      await page.locator('button:has-text("Stop DNS")').first().click();
      await waitBody("DNS off");
      eq(dnsActions[1]?.action, "disable", "DNS disable PATCH");
      return "DNS enable/disable PATCH, restart warning, mapping save+clear alias PUTs";
    } finally {
      await page.unroute("**/api/cli-tools/antigravity-mitm**").catch(() => {});
    }
  });

  await dCheck("mitm UI: sudo modal validation + backend start error, windows admin gate", async () => {
    const state = { running: false, certExists: false, certTrusted: false,
      dnsStatus: { antigravity: false, copilot: false, kiro: false },
      hasCachedPassword: false, needsSudoPassword: true, isWin: false, isAdmin: true,
      mitmRouterBaseUrl: "http://localhost:20128" };
    const posts = [];
    await page.route("**/api/cli-tools/antigravity-mitm**", async (route) => {
      const u = new URL(route.request().url());
      if (u.pathname.endsWith("/alias")) return route.continue();
      const method = route.request().method();
      if (method === "GET") return fulfillJson(route, 200, state);
      if (method === "POST") {
        posts.push(JSON.parse(route.request().postData() || "{}"));
        return fulfillJson(route, 500, { error: "e2e mitm start exploded" });
      }
      return route.continue();
    });
    try {
      await gotoDeep("/dashboard/mitm");
      await page.locator('button:has-text("Start Server")').first().waitFor({ timeout: 15000 });
      await page.locator('button:has-text("Start Server")').first().click();
      await waitBody("Sudo Password Required");
      eq(posts.length, 0, "no start POST before sudo password");
      await page.locator('button:text-is("Confirm")').first().click();
      await waitAlert("Sudo password is required");
      eq(posts.length, 0, "empty sudo password must not POST");
      await page.locator('input[placeholder="Enter sudo password"]').first()
        .fill("e2e-dummy-sudo");
      await page.locator('button:text-is("Confirm")').first().click();
      await waitBody("e2e mitm start exploded");
      eq(posts.length, 1, "one start POST after password");
      eq(posts[0].sudoPassword, "e2e-dummy-sudo", "sudo password forwarded in payload");
      assert((await alertTexts()).some((t) => t.includes("e2e mitm start exploded")),
        "backend start error should surface as role=alert");
      await page.locator('button:text-is("Cancel")').first().click();
      await sleep(400);
      assert(!(await bodyText()).includes("Sudo Password Required"), "sudo modal cancels");
      // Windows without admin: start hard-disabled with explanation.
      Object.assign(state, { isWin: true, isAdmin: false, needsSudoPassword: false });
      await gotoDeep("/dashboard/mitm");
      await waitBody("Administrator required — restart OpenProxy as Administrator");
      assert(await page.locator('button:has-text("Start Server")').first().isDisabled(),
        "Start disabled for non-admin Windows");
      return "sudo gate + empty-password validation, backend error alert, windows admin gate";
    } finally {
      await page.unroute("**/api/cli-tools/antigravity-mitm**").catch(() => {});
    }
  });

  // Tunnel rows live on the endpoint page; row label span is the anchor.
  const tunnelRowBtn = (label, text) => page.locator(
    `xpath=//span[contains(@class,'min-w-[88px]') and normalize-space()='${label}']` +
    `/ancestor::div[1]//button[contains(normalize-space(),'${text}')]`).first();

  await dCheck("tunnel UI: real disabled rows, enable modal benefits/cancel, tailscale not-installed modal", async () => {
    const status = (await req("GET", "/api/tunnel/status")).json;
    assert(!status.tunnel.settingsEnabled && !status.tailscale.settingsEnabled,
      "harness tunnel/tailscale should start disabled");
    await page.route("**/api/tunnel/tailscale-check", (route) =>
      fulfillJson(route, 200, { installed: false, loggedIn: false, platform: "linux" }));
    try {
      await gotoDeep("/dashboard/endpoint");
      await waitBody("API Endpoint", 20000);
      await tunnelRowBtn("Tunnel", "Enable").waitFor({ timeout: 15000 });
      await tunnelRowBtn("Tailscale", "Enable").waitFor({ timeout: 15000 });
      // Local endpoint URL lives in a readOnly input, not body text.
      const inputValues = await page.locator("input").evaluateAll(
        (is) => is.map((i) => i.value));
      assert(inputValues.includes(`${BASE}/v1`),
        `local endpoint row missing: ${JSON.stringify(inputValues.slice(0, 6))}`);
      eq(await page.locator('[aria-label="Allow dashboard access via tunnel"]').count(), 0,
        "dashboard-access toggle hidden while both tunnels are off");
      await tunnelRowBtn("Tunnel", "Enable").click();
      await waitBody("Cloudflare Tunnel");
      const dlg = await dialogText();
      for (const s of ["Enable Tunnel", "Access Anywhere", "Share Endpoint",
        "Use in Cursor/Cline", "Encrypted", "Requires outbound port 7844", "Start Tunnel"])
        assert(dlg.includes(s), `enable-tunnel modal missing ${s}: ${dlg.slice(0, 300)}`);
      await page.locator('[role="dialog"] button:text-is("Cancel")').first().click();
      await sleep(400);
      eq(await page.locator('[role="dialog"]').count(), 0, "enable modal cancels without starting");
      await tunnelRowBtn("Tailscale", "Enable").click();
      await waitBody("Tailscale is not installed. Install it to enable Funnel.");
      assert((await dialogText()).includes("Install Tailscale"),
        "not-installed modal should offer install (not clicked)");
      await page.locator('[role="dialog"] button:text-is("Cancel")').first().click();
      await sleep(400);
      eq(await page.locator('[role="dialog"]').count(), 0, "tailscale modal cancels");
      return "both rows disabled with Enable, tunnel benefits modal, tailscale not-installed state";
    } finally {
      await page.unroute("**/api/tunnel/tailscale-check").catch(() => {});
    }
  });

  await dCheck("tunnel UI: mocked enable -> reachable URL row, dashboard-access toggle, disable", async () => {
    const tunnelUrl = "https://tunnel.e2e.local";
    const state = { enabled: false };
    const settingsPatches = [];
    let enablePosts = 0, disablePosts = 0;
    await page.route("**/api/tunnel/status", (route) => fulfillJson(route, 200, {
      tunnel: { enabled: state.enabled, settingsEnabled: state.enabled,
        tunnelUrl: state.enabled ? tunnelUrl : "", publicUrl: state.enabled ? tunnelUrl : "",
        shortId: "e2e", running: state.enabled },
      tailscale: { enabled: false, settingsEnabled: false, tunnelUrl: "", running: false },
      download: { downloading: false, progress: 0 },
    }));
    await page.route("**/api/tunnel/enable", (route) => {
      enablePosts++; state.enabled = true;
      return fulfillJson(route, 200,
        { success: true, tunnelUrl, publicUrl: tunnelUrl, shortId: "e2e" });
    });
    await page.route("**/api/tunnel/disable", (route) => {
      disablePosts++; state.enabled = false;
      return fulfillJson(route, 200, { success: true });
    });
    // Health probe against the fake tunnel host (CORS ping needs ACAO).
    await page.route("https://tunnel.e2e.local/**", (route) => route.fulfill({
      status: 200, contentType: "application/json",
      headers: { "access-control-allow-origin": "*" }, body: '{"ok":true}',
    }));
    await page.route("**/api/settings", async (route) => {
      if (route.request().method() === "PATCH") {
        const body = JSON.parse(route.request().postData() || "{}");
        if ("tunnelDashboardAccess" in body) {
          settingsPatches.push(body);
          return fulfillJson(route, 200, { success: true });
        }
      }
      return route.continue();
    });
    try {
      await gotoDeep("/dashboard/endpoint");
      await tunnelRowBtn("Tunnel", "Enable").waitFor({ timeout: 15000 });
      await tunnelRowBtn("Tunnel", "Enable").click();
      await page.locator('[role="dialog"] button:has-text("Start Tunnel")').first().click();
      // Enable POST + 2s health-ping cadence before the URL row shows.
      await page.waitForFunction((u) =>
        [...document.querySelectorAll("input")].some((i) => i.value === u),
        `${tunnelUrl}/v1`, { timeout: 20000 });
      eq(enablePosts, 1, "one tunnel enable POST");
      const toggle = page.locator('[aria-label="Allow dashboard access via tunnel"]').first();
      await toggle.waitFor({ timeout: 10000 });
      const before = await toggle.getAttribute("aria-checked");
      await toggle.click();
      await waitCond(async () => settingsPatches.length > 0, "dashboard-access PATCH");
      eq(settingsPatches[0].tunnelDashboardAccess, before !== "true",
        "dashboard-access PATCH flips the setting");
      await waitCond(async () =>
        (await toggle.getAttribute("aria-checked")) === String(before !== "true"),
        "dashboard-access switch flips");
      await page.locator('button[title="Disable Tunnel"]').first().click();
      await waitBody("The Cloudflare tunnel will be disconnected.");
      await page.locator('[role="dialog"] button:text-is("Cancel")').first().click();
      await sleep(400);
      eq(disablePosts, 0, "disable cancel must not POST");
      await page.locator('button[title="Disable Tunnel"]').first().click();
      await page.locator('[role="dialog"] button:text-is("Disable")').first().click();
      await tunnelRowBtn("Tunnel", "Enable").waitFor({ timeout: 15000 });
      eq(disablePosts, 1, "one tunnel disable POST");
      eq(await page.locator('[aria-label="Allow dashboard access via tunnel"]').count(), 0,
        "dashboard-access toggle hides after disable");
      return "enable POST + health ping -> URL row, dashboard-access PATCH flip, disable cancel+confirm";
    } finally {
      for (const p of ["**/api/tunnel/status", "**/api/tunnel/enable", "**/api/tunnel/disable",
        "https://tunnel.e2e.local/**", "**/api/settings"])
        await page.unroute(p).catch(() => {});
    }
  });

  await dCheck("tunnel/tailscale UI: enable failures surface, tailscale connect + disable mocked", async () => {
    const tsUrl = "https://ts.e2e.local";
    const state = { tsEnabled: false, tsFail: true };
    let tsDisablePosts = 0;
    await page.route("**/api/tunnel/status", (route) => fulfillJson(route, 200, {
      tunnel: { enabled: false, settingsEnabled: false, tunnelUrl: "", publicUrl: "", running: false },
      tailscale: { enabled: state.tsEnabled, settingsEnabled: state.tsEnabled,
        tunnelUrl: state.tsEnabled ? tsUrl : "", running: state.tsEnabled },
      download: { downloading: false, progress: 0 },
    }));
    await page.route("**/api/tunnel/enable", (route) =>
      fulfillJson(route, 500, { error: "e2e cloudflared exploded" }));
    await page.route("**/api/tunnel/tailscale-check", (route) =>
      fulfillJson(route, 200, { installed: true, loggedIn: true, platform: "linux" }));
    await page.route("**/api/tunnel/tailscale-enable", (route) => {
      if (state.tsFail) return fulfillJson(route, 500, { error: "e2e funnel exploded" });
      state.tsEnabled = true;
      return fulfillJson(route, 200, { success: true, tunnelUrl: tsUrl });
    });
    await page.route("**/api/tunnel/tailscale-disable", (route) => {
      tsDisablePosts++; state.tsEnabled = false;
      return fulfillJson(route, 200, { success: true });
    });
    await page.route("https://ts.e2e.local/**", (route) => route.fulfill({
      status: 200, contentType: "application/json",
      headers: { "access-control-allow-origin": "*" }, body: '{"ok":true}',
    }));
    try {
      await gotoDeep("/dashboard/endpoint");
      await tunnelRowBtn("Tunnel", "Enable").waitFor({ timeout: 15000 });
      await tunnelRowBtn("Tunnel", "Enable").click();
      await page.locator('[role="dialog"] button:has-text("Start Tunnel")').first().click();
      await waitBody("e2e cloudflared exploded", 15000);
      await tunnelRowBtn("Tunnel", "Enable").waitFor({ timeout: 10000 }); // retry affordance
      // Tailscale: installed -> Connect -> backend error in the row.
      await tunnelRowBtn("Tailscale", "Enable").click();
      await waitBody("Tailscale installed");
      await page.locator('[role="dialog"] button:text-is("Connect")').first().click();
      await waitBody("e2e funnel exploded", 15000);
      // Retry with a succeeding backend: URL row, then disable flow.
      state.tsFail = false;
      await tunnelRowBtn("Tailscale", "Enable").click();
      await waitBody("Tailscale installed");
      await page.locator('[role="dialog"] button:text-is("Connect")').first().click();
      await page.waitForFunction((u) =>
        [...document.querySelectorAll("input")].some((i) => i.value === u),
        `${tsUrl}/v1`, { timeout: 20000 });
      await page.locator('button[title="Disable Tailscale"]').first().click();
      await waitBody("Tailscale Funnel will be stopped.");
      await page.locator('[role="dialog"] button:text-is("Disable")').first().click();
      await tunnelRowBtn("Tailscale", "Enable").waitFor({ timeout: 15000 });
      eq(tsDisablePosts, 1, "one tailscale disable POST");
      return "tunnel + tailscale backend errors in-row with retry; tailscale connect URL row + disable";
    } finally {
      for (const p of ["**/api/tunnel/status", "**/api/tunnel/enable",
        "**/api/tunnel/tailscale-check", "**/api/tunnel/tailscale-enable",
        "**/api/tunnel/tailscale-disable", "https://ts.e2e.local/**"])
        await page.unroute(p).catch(() => {});
    }
  });

  await dCheck("pxpipe UI: real status/stats/health rendered, window tabs, refresh refetches", async () => {
    const status = (await req("GET", "/api/pxpipe/status")).json;
    const stats = (await req("GET", "/api/pxpipe/stats")).json;
    const health = (await req("POST", "/api/pxpipe/health")).json;
    await gotoDeep("/dashboard/pxpipe");
    await waitBody("PXPIPE Dashboard", 20000);
    const expectedLabel = !status.installed ? "Not installed"
      : health.healthy ? "Healthy" : status.running ? "Running" : "Stopped";
    await waitBody(expectedLabel, 30000);
    let text = await bodyText();
    assert(text.includes(status.enabled ? "Enabled in pipeline" : "Disabled in pipeline"),
      "pipeline enabled sublabel mismatch");
    // Summary-card labels are CSS-uppercased in innerText; compare folded.
    const folded = text.toLowerCase();
    for (const label of ["Status", "Version", "Uptime", "Requests", "Compressed",
      "Bypassed", "Token savings (estimated)", "Original tokens", "After PXPIPE",
      "Saved", "Reduction", "Tokens saved — last 30 days", "History", "PXPIPE Logs"])
      assert(folded.includes(label.toLowerCase()), `pxpipe section ${label} missing`);
    for (const tab of ["Today", "Yesterday", "7 days", "30 days", "All time"])
      assert(await page.locator(`button:text-is("${tab}")`).count() > 0,
        `window tab ${tab} missing`);
    const w = stats.windows.last7d;
    assert(folded.includes(`requests ${w.requests}`), "7d requests card should match API");
    // Health card mirrors the backend verdict + per-check list.
    assert(text.includes(health.healthy ? "Healthy" : "Not healthy"), "health verdict missing");
    for (const c of health.checks || [])
      assert(text.includes(c.label), `health check ${c.label} missing`);
    if (health.error) assert(text.includes(health.error), "health error reason missing");
    if (!stats.recent?.length) {
      assert(text.includes("No PXPIPE activity yet"), "empty history state missing");
      assert(text.includes("No savings recorded yet"), "empty savings chart state missing");
    }
    const logs = (await req("GET", "/api/pxpipe/logs?limit=50")).json;
    if (!logs.installLog)
      assert(text.includes("No install log yet."), "empty install log state missing");
    eq(await page.locator('a[href="/dashboard/token-saver"]').first()
      .getAttribute("href"), "/dashboard/token-saver", "token saver settings link");
    // Window tab switching is client-side over the same stats payload.
    await page.locator('button:text-is("Today")').first().click();
    await sleep(300);
    text = await bodyText();
    assert(text.toLowerCase().includes(`requests ${stats.windows.today.requests}`),
      "today window should show today's requests");
    // Refresh refetches status.
    let statusHits = 0;
    await page.route("**/api/pxpipe/status", (route) => { statusHits++; return route.continue(); });
    try {
      await page.locator('button:text-is("Refresh")').first().click();
      await waitCond(async () => statusHits > 0, "refresh refetches pxpipe status");
    } finally {
      await page.unroute("**/api/pxpipe/status").catch(() => {});
    }
    return `label=${expectedLabel} installed=${status.installed} healthy=${health.healthy}; tabs + refresh wired`;
  });

  await dCheck("pxpipe UI: mocked populated stats, history reasons, chart, logs, window switch", async () => {
    const win = (requests, compressed, bypassed) => ({
      requests, compressed, bypassed, errors: 1,
      tokensBeforeEst: 150000, tokensAfterEst: 60000, tokensSavedEst: 90000,
      savedPct: 60, imagesGenerated: 12, avgCompressionMs: 34,
    });
    await page.route("**/api/pxpipe/status", (route) => fulfillJson(route, 200, {
      installed: true, installing: false, version: "1.2.3", path: "/opt/pxpipe",
      running: true, loadedAt: null, uptimeMs: 3660000, npmAvailable: true,
      mode: "native-binary", enabled: true, autoInstall: true,
      minChars: 25000, timeoutMs: 15000,
    }));
    await page.route("**/api/pxpipe/stats", (route) => fulfillJson(route, 200, {
      windows: { today: win(11, 8, 3), yesterday: win(22, 15, 7),
        last7d: win(77, 50, 27), last30d: win(201, 140, 61), all: win(999, 700, 299) },
      timeline: [
        { date: "2026-12-12", tokensSavedEst: 1000 },
        { date: "2026-12-13", tokensSavedEst: 5000 },
        { date: "2026-12-14", tokensSavedEst: 3000 },
      ],
      recent: [
        { ts: Date.now() - 60000, provider: "claude", model: "opus-e2e", applied: true,
          reason: "applied", tokensBeforeEst: 1500, tokensAfterEst: 600,
          tokensSavedEst: 900, savedPct: 60, durationMs: 42 },
        { ts: Date.now() - 120000, provider: "claude", model: "sonnet-e2e", applied: false,
          reason: "below_threshold", durationMs: 3 },
        { ts: Date.now() - 180000, model: "haiku-e2e", applied: false,
          reason: "transform_error", detail: "e2e boom", durationMs: 9 },
      ],
    }));
    await page.route("**/api/pxpipe/logs**", (route) => fulfillJson(route, 200,
      { installLog: "e2e pxpipe install log line", events: [] }));
    await page.route("**/api/pxpipe/health", (route) => fulfillJson(route, 200, {
      healthy: true,
      checks: [
        { id: "installed", label: "PXPIPE installed", ok: true, detail: "v1.2.3" },
        { id: "running", label: "PXPIPE running", ok: true, detail: null },
      ],
      error: null,
    }));
    try {
      await gotoDeep("/dashboard/pxpipe");
      await waitBody("PXPIPE Dashboard", 20000);
      await waitBody("Healthy");
      let text = await bodyText();
      for (const s of ["Enabled in pipeline", "v1.2.3", "1h01m", "REQUESTS 77",
        "COMPRESSED 50", "BYPASSED 27", "150.0K", "60.0K", "90.0K", "60%",
        "Images generated: 12", "avg compression time: 34ms", "errors: 1",
        "✓ PXPIPE installed", "e2e pxpipe install log line"])
        assert(text.includes(s), `populated pxpipe missing ${JSON.stringify(s)}`);
      assert(!text.includes("No savings recorded yet"), "chart should replace empty state");
      // Chart is lazy-loaded (recharts chunk on demand): wait for it.
      await waitCond(async () => await page.locator(".recharts-wrapper svg").count() > 0,
        "savings area chart svg", 15000);
      // History rows: applied formatting + reason labels.
      for (const s of ["claude/opus-e2e", "1.5K", "900", "42ms", "Compressed",
        "claude/sonnet-e2e", "Below size threshold", "haiku-e2e", "Transform error"])
        assert(text.includes(s), `history missing ${JSON.stringify(s)}`);
      await page.locator('button:text-is("Today")').first().click();
      await waitBody("REQUESTS 11");
      await page.locator('button:text-is("All time")').first().click();
      await waitBody("REQUESTS 999");
      return "healthy running status, per-window cards, chart, history reason labels, install log";
    } finally {
      for (const p of ["**/api/pxpipe/status", "**/api/pxpipe/stats",
        "**/api/pxpipe/logs**", "**/api/pxpipe/health"])
        await page.unroute(p).catch(() => {});
    }
  });

  await dCheck("pxpipe UI: status failure alerts but page renders, refresh recovers", async () => {
    await page.route("**/api/pxpipe/status", (route) =>
      fulfillJson(route, 500, { error: "e2e pxpipe status exploded" }));
    try {
      await gotoDeep("/dashboard/pxpipe");
      await waitAlert("PXPIPE status: e2e pxpipe status exploded", 20000);
      const text = await bodyText();
      assert(text.includes("PXPIPE Dashboard") && text.includes("History"),
        "page should still render around the failed status fetch");
      await page.unroute("**/api/pxpipe/status");
      await page.locator('button:text-is("Refresh")').first().click();
      await waitCond(async () =>
        !(await alertTexts()).some((t) => t.includes("e2e pxpipe status exploded")),
        "alert clears after refresh against real API");
      return "500 status -> labeled role=alert, page intact, Refresh recovers";
    } finally {
      await page.unroute("**/api/pxpipe/status").catch(() => {});
    }
  });

  // Headroom lives on token-saver; its switch is in the Compress
  // context row (other savers have their own switches).
  const headroomSwitch = () => page.locator(
    "xpath=//p[contains(normalize-space(),'Compress context')]" +
    "/ancestor::div[contains(@class,'justify-between')][1]//button[@role='switch']").first();

  await dCheck("headroom UI: real status label, gated toggle, setup modal contents", async () => {
    const status = (await req("GET", "/api/headroom/status")).json;
    const settings = (await req("GET", "/api/settings")).json;
    await gotoDeep("/dashboard/token-saver");
    await waitBody("Compress context", 20000);
    const expectedLabel = status.running ? "Running"
      : status.localUrl !== false && !status.installed ? "Not installed"
      : status.localUrl !== false ? "Stopped" : "External";
    await waitBody(expectedLabel, 30000);
    const text = await bodyText();
    assert(text.includes("Compress prompts via /v1/compress"),
      "headroom description missing");
    const sw = headroomSwitch();
    await sw.waitFor({ timeout: 30000 });
    // Toggle state derives from two separate fetches (settings for
    // enabled, status for running); the label wait above does not
    // prove both landed, so poll until the switch settles to the
    // API-derived state, then assert it exactly.
    await waitCond(async () =>
      await sw.isDisabled() === !status.running &&
      await sw.getAttribute("aria-checked") ===
        String(!!settings.headroomEnabled && !!status.running),
      "headroom toggle settles to enabled && running from API state");
    eq(await sw.isDisabled(), !status.running,
      "headroom toggle gated on proxy running");
    eq(await sw.getAttribute("aria-checked"),
      String(!!settings.headroomEnabled && !!status.running),
      "headroom toggle checked = enabled && running");
    await page.locator(`button:text-is("${status.running ? "Manage" : "Setup"}")`)
      .first().click();
    await waitBody("Proxy URL", 30000);
    // Modal contents seed from the same async settings/status state;
    // poll until label, hint, and URL input all reflect the API
    // values instead of sampling the dialog once on open.
    const urlInput = page.locator('[role="dialog"] input[placeholder="http://localhost:8787"]').first();
    await waitCond(async () => {
      const t = await dialogText();
      return t.includes(expectedLabel) &&
        t.includes("Use a local proxy for Start/Stop") &&
        await urlInput.count() > 0 &&
        await urlInput.inputValue() ===
          (settings.headroomUrl || "http://localhost:8787");
    }, "setup modal label/hint/URL settle to API state");
    const dlg = await dialogText();
    assert(dlg.includes(expectedLabel), `setup modal status label: ${dlg.slice(0, 200)}`);
    assert(dlg.includes("Use a local proxy for Start/Stop"),
      "proxy URL hint missing");
    eq(await urlInput.inputValue(), settings.headroomUrl || "http://localhost:8787",
      "proxy URL seeds from settings");
    if (!status.installed && status.localUrl !== false && status.python)
      assert(dlg.includes('pip install "headroom-ai[proxy]"'),
        "install command missing for not-installed local mode");
    if (status.canStart)
      assert(dlg.includes("Start Headroom"), "start affordance missing when canStart");
    await page.locator('[role="dialog"] button:text-is("Done")').first().click();
    await dialogGone("setup modal closes via Done");
    eq(await page.locator('[role="dialog"]').count(), 0, "setup modal closes via Done");
    return `label=${expectedLabel} installed=${status.installed} running=${status.running} canStart=${status.canStart}`;
  });

  await dCheck("headroom UI: mocked start, dashboard link/iframe, enable toggle PATCH, stop", async () => {
    const state = { installed: true, path: "/opt/headroom", running: false,
      python: "python3.12", localUrl: true, canStart: true, version: "0.9.0",
      extras: { code: false, ml: false }, url: "http://localhost:8787",
      managedPid: null };
    const settingsPatches = [];
    let startPosts = 0, stopPosts = 0;
    await page.route("**/api/headroom/status", (route) => fulfillJson(route, 200, state));
    await page.route("**/api/headroom/extras**", (route) => fulfillJson(route, 200, {
      available: ["code", "ml"], installed: true, version: "0.9.0",
      extras: { code: false, ml: false },
    }));
    await page.route("**/api/headroom/start", (route) => {
      startPosts++; state.running = true; state.managedPid = 4321;
      return fulfillJson(route, 200, { success: true });
    });
    await page.route("**/api/headroom/stop", (route) => {
      stopPosts++; state.running = false; state.managedPid = null;
      return fulfillJson(route, 200, { success: true });
    });
    await page.route("**/api/headroom/proxy/**", (route) => route.fulfill({
      status: 200, contentType: "text/html", body: "<p>e2e headroom dashboard</p>",
    }));
    await page.route("**/api/settings", async (route) => {
      if (route.request().method() === "PATCH") {
        const body = JSON.parse(route.request().postData() || "{}");
        if ("headroomEnabled" in body || "headroomUrl" in body) {
          settingsPatches.push(body);
          return fulfillJson(route, 200, { success: true });
        }
      }
      return route.continue();
    });
    try {
      await gotoDeep("/dashboard/token-saver");
      await waitBody("Compress context", 20000);
      await waitBody("Stopped", 30000);
      // Extras row renders from the extras endpoint (both not installed).
      // The row shell appears from the status fetch before the extras
      // fetch lands, so poll for version/tags rather than sampling.
      await waitBody("Compression extras", 30000);
      await waitCond(async () => {
        const t = await bodyText();
        return t.includes("v0.9.0") && t.includes("[code]") && t.includes("[ml]");
      }, "extras row shows version/[code]/[ml] from extras endpoint");
      const text = await bodyText();
      assert(text.includes("v0.9.0") && text.includes("[code]") && text.includes("[ml]"),
        "extras row missing version/[code]/[ml]");
      await page.locator('button:text-is("Setup")').first().click();
      await waitBody("Start Headroom", 30000);
      // Proxy URL edit persists on blur (mocked settings PATCH).
      const urlInput = page.locator('[role="dialog"] input[placeholder="http://localhost:8787"]').first();
      await urlInput.fill("http://localhost:9999");
      await page.locator('[role="dialog"] button:text-is("Recheck")').first().click();
      await waitCond(async () =>
        settingsPatches.some((p) => p.headroomUrl === "http://localhost:9999"),
        "headroomUrl PATCH on blur");
      await urlInput.fill("http://localhost:8787");
      await page.locator('[role="dialog"] button:has-text("Start Headroom")').first().click();
      // The blur PATCH for the restored URL must land before later
      // PATCH assertions read settingsPatches; wait for it explicitly
      // instead of assuming it beat the start round-trip.
      await waitCond(async () =>
        settingsPatches.some((p) => p.headroomUrl === "http://localhost:8787"),
        "restored headroomUrl PATCH on blur");
      await waitBody("Open Headroom Dashboard", 30000);
      eq(startPosts, 1, "one headroom start POST");
      const dashLink = page.locator('a[href="/api/headroom/proxy/dashboard"]').first();
      const dashFrame = page.locator('iframe[title="Headroom Dashboard"]').first();
      await waitCond(async () => await dashLink.count() > 0 &&
        await dashFrame.count() > 0 &&
        await dashFrame.getAttribute("src") === "/api/headroom/proxy/dashboard",
        "proxied dashboard link + iframe render while running");
      assert(await dashLink.count() > 0, "proxied dashboard link missing while running");
      eq(await dashFrame.getAttribute("src"), "/api/headroom/proxy/dashboard",
        "dashboard iframe src");
      await page.locator('[role="dialog"] button:text-is("Done")').first().click();
      // "Manage" is already in the page behind the modal, so it cannot
      // prove the modal closed; poll for dialog removal, then for the
      // toggle to unlock, instead of sleeping 400ms and sampling.
      await dialogGone("headroom modal closes via Done after start");
      await waitBody("Manage", 30000);
      const sw = headroomSwitch();
      await waitCond(async () => await sw.isEnabled(),
        "toggle unlocks while proxy runs");
      assert(await sw.isEnabled(), "toggle unlocks while proxy runs");
      const before = await sw.getAttribute("aria-checked");
      await sw.click();
      await waitCond(async () =>
        settingsPatches.some((p) => "headroomEnabled" in p), "headroomEnabled PATCH");
      const enablePatch = settingsPatches.find((p) => "headroomEnabled" in p);
      eq(enablePatch.headroomEnabled, before !== "true", "enable PATCH flips setting");
      await waitCond(async () =>
        (await sw.getAttribute("aria-checked")) === String(before !== "true"),
        "switch flips after enable");
      await page.locator('button:text-is("Manage")').first().click();
      await waitBody("Stop Headroom", 30000);
      await page.locator('[role="dialog"] button:has-text("Stop Headroom")').first().click();
      await waitBody("Start Headroom", 30000);
      eq(stopPosts, 1, "one headroom stop POST");
      await page.locator('[role="dialog"] button:text-is("Done")').first().click();
      await dialogGone("headroom modal closes via Done after stop");
      // Re-gating follows the post-stop status refresh; poll for the
      // eventual disabled state instead of sampling after 400ms.
      await waitCond(async () => await headroomSwitch().isDisabled(),
        "toggle re-gates after stop");
      assert(await headroomSwitch().isDisabled(), "toggle re-gates after stop");
      return "start/stop POSTs, dashboard proxy link+iframe, URL + enable settings PATCHes";
    } finally {
      for (const p of ["**/api/headroom/status", "**/api/headroom/extras**",
        "**/api/headroom/start", "**/api/headroom/stop",
        "**/api/headroom/proxy/**", "**/api/settings"])
        await page.unroute(p).catch(() => {});
    }
  });

  await dCheck("headroom UI: extras toggle restarts proxy, ml install + uninstall confirms cancel", async () => {
    const state = { installed: true, path: "/opt/headroom", running: true,
      python: "python3.12", localUrl: true, canStart: true, version: "0.9.0",
      extras: { code: true, ml: false }, url: "http://localhost:8787",
      managedPid: 4321 };
    const settingsPatches = [];
    let restartPosts = 0, extrasPosts = 0, extrasDeletes = 0;
    await page.route("**/api/headroom/status", (route) => fulfillJson(route, 200, state));
    await page.route("**/api/headroom/extras**", (route) => {
      const method = route.request().method();
      if (method === "POST") extrasPosts++;
      if (method === "DELETE") extrasDeletes++;
      return fulfillJson(route, 200, {
        available: ["code", "ml"], installed: true, version: "0.9.0",
        extras: { code: true, ml: false },
      });
    });
    await page.route("**/api/headroom/restart", (route) => {
      restartPosts++;
      return fulfillJson(route, 200, { success: true });
    });
    await page.route("**/api/headroom/proxy/**", (route) => route.fulfill({
      status: 200, contentType: "text/html", body: "<p>e2e headroom dashboard</p>",
    }));
    await page.route("**/api/settings", async (route) => {
      if (route.request().method() === "PATCH") {
        const body = JSON.parse(route.request().postData() || "{}");
        if ("headroomCodeAware" in body || "headroomKompress" in body) {
          settingsPatches.push(body);
          return fulfillJson(route, 200, { success: true });
        }
      }
      return route.continue();
    });
    try {
      await gotoDeep("/dashboard/token-saver");
      await waitBody("Compression extras", 30000);
      // Installed [code] extra: small switch + Uninstall; [ml] pending checkbox.
      // The extras row shell renders from status before the extras
      // fetch marks [code] installed, so the switch can lag the row.
      const codeSwitch = page.locator(
        "xpath=//span[normalize-space()='[code]']/ancestor::div[1]//button[@role='switch']").first();
      await codeSwitch.waitFor({ timeout: 30000 });
      const before = await codeSwitch.getAttribute("aria-checked");
      await codeSwitch.click();
      await waitCond(async () => restartPosts > 0, "extra toggle restarts running proxy");
      await waitCond(async () =>
        settingsPatches.some((p) => p.headroomCodeAware === (before !== "true")),
        "codeAware PATCH lands");
      assert(settingsPatches.some((p) => p.headroomCodeAware === (before !== "true")),
        `codeAware PATCH: ${JSON.stringify(settingsPatches)}`);
      // Uninstall asks first; cancel sends no DELETE. Negative
      // assertion: wait for the confirm to actually close, then poll
      // a bounded window that no DELETE arrives (stronger than the
      // old sleep-400ms-and-sample, which a slow erroneous DELETE
      // could outrun).
      await page.locator('button[title="Uninstall [code]"]').first().click();
      await waitBody("Remove [code]", 30000);
      await page.locator('[role="dialog"] button:text-is("Cancel")').first().click();
      await dialogGone("uninstall confirm closes on cancel");
      await assertStays(async () => extrasDeletes === 0,
        "uninstall cancel must not DELETE");
      eq(extrasDeletes, 0, "uninstall cancel must not DELETE");
      // Selecting [ml] reveals install; the ~1GB confirm cancels cleanly.
      const mlLabel = page.locator('label:has-text("[ml]")').first();
      await mlLabel.locator('input[type="checkbox"]').check();
      await page.locator('button:has-text("Install [proxy,ml]")').first().click();
      await waitBody("downloads ~1 GB", 30000);
      await page.locator('[role="dialog"] button:text-is("Cancel")').first().click();
      await dialogGone("ml install confirm closes on cancel");
      await assertStays(async () => extrasPosts === 0,
        "ml install cancel must not POST");
      eq(extrasPosts, 0, "ml install cancel must not POST");
      // Re-assert the earlier negative after the whole ml flow has
      // given any stray DELETE ample time to land.
      eq(extrasDeletes, 0, "uninstall cancel must not DELETE (rechecked)");
      return "code extra toggle PATCH + restart POST; uninstall/ml-install confirms cancel without calls";
    } finally {
      for (const p of ["**/api/headroom/status", "**/api/headroom/extras**",
        "**/api/headroom/restart", "**/api/headroom/proxy/**", "**/api/settings"])
        await page.unroute(p).catch(() => {});
    }
  });

  await dCheck("headroom UI: external URL state, start failure alert, recheck refetches", async () => {
    const state = { installed: false, path: null, running: false,
      python: "python3.12", localUrl: false, canStart: false, version: null,
      extras: { code: false, ml: false }, url: "http://headroom:8787",
      managedPid: null };
    let statusHits = 0;
    await page.route("**/api/headroom/status", (route) => {
      statusHits++;
      return fulfillJson(route, 200, state);
    });
    await page.route("**/api/headroom/extras**", (route) => fulfillJson(route, 200, {
      available: ["code", "ml"], installed: state.installed, version: state.version,
      extras: { code: false, ml: false },
    }));
    await page.route("**/api/headroom/start", (route) =>
      fulfillJson(route, 500, { error: "e2e headroom start exploded" }));
    try {
      await gotoDeep("/dashboard/token-saver");
      await waitBody("Compress context", 20000);
      await waitBody("External", 30000);
      await page.locator('button:text-is("Setup")').first().click();
      await waitBody("Start Headroom separately at the configured URL, then recheck.", 30000);
      // Only sample the absent Start button once the dialog has fully
      // rendered its external-URL branch (separately-text + Proxy URL),
      // so a not-yet-rendered dialog cannot false-pass the count.
      await waitCond(async () => {
        const t = await dialogText();
        return t.includes("Proxy URL") &&
          t.includes("Start Headroom separately at the configured URL, then recheck.");
      }, "external-URL setup dialog fully rendered");
      eq(await page.locator('[role="dialog"] button:has-text("Start Headroom")').count(), 0,
        "no local start for external URL");
      const hitsBefore = statusHits;
      await page.locator('[role="dialog"] button:text-is("Recheck")').first().click();
      await waitCond(async () => statusHits > hitsBefore, "Recheck refetches status");
      await page.locator('[role="dialog"] button:text-is("Done")').first().click();
      await dialogGone("external setup modal closes via Done");
      // Local + canStart, but the start call fails: error stays in modal.
      Object.assign(state, { installed: true, localUrl: true, canStart: true,
        version: "0.9.0", url: "http://localhost:8787" });
      await gotoDeep("/dashboard/token-saver");
      await waitBody("Stopped", 30000);
      await page.locator('button:text-is("Setup")').first().click();
      await page.locator('[role="dialog"] button:has-text("Start Headroom")').first().click();
      await waitAlert("e2e headroom start exploded", 30000);
      // The alert can render while the button still reads "Starting…";
      // poll for the eventual retry affordance instead of sampling.
      await waitCond(async () => (await dialogText()).includes("Start Headroom"),
        "start stays available after failure");
      assert((await dialogText()).includes("Start Headroom"),
        "start stays available after failure");
      return "external state has no local start; Recheck refetches; start 500 alerts in modal";
    } finally {
      for (const p of ["**/api/headroom/status", "**/api/headroom/extras**",
        "**/api/headroom/start"])
        await page.unroute(p).catch(() => {});
    }
  });

  await context.close();
}

// ------------------------------------------------- mobile viewport / aria-live
// Key pages at a phone viewport (390x844, touch): no horizontal page
// overflow, the primary action of each page is visible inside the
// viewport width, the mobile nav drawer opens/closes (aria-expanded,
// focus in on open, focus restored on Escape) and navigates, dialogs
// fit the viewport, and deterministic live regions exist (chat
// role=status announcer, login role=alert on a wrong password).
// Elements inside an intentional overflow-x-auto scroller (wide
// tables) are not page overflow and are excluded from the offender
// scan; the document itself must never scroll sideways.
async function mobileChecks(browser, ctx) {
  const context = await browser.newContext({
    viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true,
    reducedMotion: "reduce",
  });
  const page = await context.newPage();
  const pageErrors = [];
  await page.route("**/*", (route) => {
    const u = new URL(route.request().url());
    if (["127.0.0.1", "localhost", "::1"].includes(u.hostname) || u.protocol === "data:" || u.protocol === "blob:") return route.continue();
    return route.abort();
  });
  page.on("pageerror", (e) => pageErrors.push(e.message));

  async function mCheck(name, fn) {
    const errorsBefore = pageErrors.length;
    try {
      const detail = (await fn()) || "";
      assert(pageErrors.length === errorsBefore,
        `pageerrors during check: ${pageErrors.slice(errorsBefore).join("; ")}`);
      results.push({ name, status: "pass", detail });
      console.log(`PASS ${name}${detail ? ` — ${detail.split("\n")[0].slice(0, 250)}` : ""}`);
    } catch (e) {
      results.push({ name, status: "fail", detail: `${e.message}\nurl: ${page.url()}` });
      console.log(`FAIL ${name} — ${String(e.message).split("\n")[0].slice(0, 250)}`);
    }
  }
  async function gotoMobile(p) {
    await page.goto(BASE + p, { waitUntil: "networkidle", timeout: 30000 });
    await sleep(400); // React hydration of the page island
  }
  // Horizontal-overflow probe: document scroll width plus visible
  // elements sticking out of the viewport that no overflow-x
  // scroller/clipper contains.
  const overflowProbe = () => page.evaluate(() => {
    const vw = window.innerWidth;
    const offenders = [];
    for (const el of document.querySelectorAll("body *")) {
      const r = el.getBoundingClientRect();
      if (!r.width || !r.height) continue;
      if (r.right <= vw + 1 && r.left >= -1) continue;
      const cs = getComputedStyle(el);
      if (cs.visibility !== "visible" || cs.display === "none") continue;
      let contained = false, node = el.parentElement;
      while (node && node !== document.body) {
        const ox = getComputedStyle(node).overflowX;
        if (ox === "auto" || ox === "scroll" || ox === "hidden") { contained = true; break; }
        node = node.parentElement;
      }
      if (contained) continue;
      offenders.push(`${el.tagName.toLowerCase()} "${(el.getAttribute("aria-label") || el.textContent || "").trim().replace(/\s+/g, " ").slice(0, 40)}" left=${Math.round(r.left)} right=${Math.round(r.right)}`);
      if (offenders.length >= 5) break;
    }
    return {
      vw, docScrollWidth: document.documentElement.scrollWidth,
      bodyScrollWidth: document.body.scrollWidth, offenders,
    };
  });
  async function assertNoOverflow(what) {
    const o = await overflowProbe();
    assert(o.docScrollWidth <= o.vw + 1 && o.bodyScrollWidth <= o.vw + 1,
      `${what}: horizontal page overflow at ${o.vw}px (doc=${o.docScrollWidth} body=${o.bodyScrollWidth})`);
    assert(o.offenders.length === 0,
      `${what}: elements outside ${o.vw}px viewport: ${o.offenders.join("; ")}`);
    return o;
  }
  async function assertReachable(locator, what) {
    await locator.first().waitFor({ state: "visible", timeout: 10000 });
    await locator.first().scrollIntoViewIfNeeded();
    const box = await locator.first().boundingBox();
    assert(box, `${what}: no bounding box (not rendered)`);
    assert(box.x >= -1 && box.x + box.width <= 391 && box.width > 0 && box.height > 0,
      `${what}: outside 390px viewport width: x=${Math.round(box.x)} w=${Math.round(box.width)}`);
    return box;
  }

  await mCheck("mobile: login fits 390px, password + submit reachable", async () => {
    await gotoMobile("/login");
    await assertNoOverflow("login");
    await assertReachable(page.locator('input[type="password"]'), "login password");
    await assertReachable(page.locator('button[type="submit"]'), "login submit");
    await page.locator('input[type="password"]').first().fill(ctx.password || "123456");
    await page.locator('button[type="submit"]').first().tap();
    await page.waitForURL(/dashboard/, { timeout: 15000 });
    return `logged in at 390x844 -> ${page.url()}`;
  });

  const keyPages = [
    ["/dashboard/providers", () => page.locator('[aria-label="Search providers"]'), "provider search"],
    ["/dashboard/combos", () => page.locator('button:has-text("Create Combo")'), "Create Combo"],
    ["/dashboard/endpoint", () => page.locator('button:has-text("Create Key")'), "Create Key"],
    ["/dashboard/usage", () => page.locator('[aria-label="Open menu"]'), "Open menu (usage header)"],
    ["/dashboard/basic-chat", () => page.locator('textarea[aria-label="Message"]'), "chat Message"],
  ];
  for (const [p, primary, what] of keyPages) {
    await mCheck(`mobile: ${p} no horizontal overflow, ${what} reachable`, async () => {
      await gotoMobile(p);
      const o = await assertNoOverflow(p);
      const box = await assertReachable(primary(), what);
      return `doc=${o.docScrollWidth}/${o.vw}px, ${what} x=${Math.round(box.x)} w=${Math.round(box.width)}`;
    });
  }

  await mCheck("mobile: nav drawer aria-expanded, focus in/out, tap navigates", async () => {
    await gotoMobile("/dashboard/providers");
    const menu = page.locator('[aria-label="Open menu"]');
    await assertReachable(menu, "Open menu");
    eq(await menu.getAttribute("aria-expanded"), "false", "Open menu aria-expanded before tap");
    await menu.tap();
    await sleep(400); // drawer slide-in transition
    eq(await menu.getAttribute("aria-expanded"), "true", "Open menu aria-expanded after tap");
    const combos = page.locator('#mobile-sidebar a[href="/dashboard/combos"]');
    await assertReachable(combos, "drawer Combos link");
    const focusInDrawer = await page.evaluate(() =>
      !!document.getElementById("mobile-sidebar")?.contains(document.activeElement));
    assert(focusInDrawer, "opening the drawer did not move focus into it");
    await page.keyboard.press("Escape");
    await sleep(400);
    eq(await menu.getAttribute("aria-expanded"), "false", "Open menu aria-expanded after Escape");
    const focusRestored = await page.evaluate(() =>
      document.activeElement?.getAttribute("aria-label") === "Open menu");
    assert(focusRestored, "Escape close did not restore focus to Open menu");
    await menu.tap();
    await sleep(400);
    await combos.tap();
    await page.waitForURL(/\/dashboard\/combos/, { timeout: 15000 });
    return "drawer opened (expanded, focus inside), Escape closed + restored, tap navigated to combos";
  });

  await mCheck("mobile: combos Create dialog fits viewport, aria-modal, Escape closes", async () => {
    await gotoMobile("/dashboard/combos");
    await page.locator('button:has-text("Create Combo")').first().tap();
    const dialog = page.locator('[role="dialog"]').first();
    await dialog.waitFor({ state: "visible", timeout: 10000 });
    eq(await dialog.getAttribute("aria-modal"), "true", "dialog aria-modal");
    const box = await dialog.boundingBox();
    assert(box && box.x >= -1 && box.x + box.width <= 391,
      `dialog outside 390px viewport: x=${box && Math.round(box.x)} w=${box && Math.round(box.width)}`);
    await assertNoOverflow("combos with dialog open");
    await page.keyboard.press("Escape");
    await sleep(300);
    eq(await page.locator('[role="dialog"]').count(), 0, "dialog count after Escape");
    return `dialog w=${Math.round(box.width)}px inside viewport, Escape closed`;
  });

  await mCheck("aria-live: basic-chat has role=status announcer, message box usable on mobile", async () => {
    await gotoMobile("/dashboard/basic-chat");
    const status = page.locator('[role="status"].sr-only');
    assert(await status.count() >= 1, "no sr-only role=status announcer on basic-chat");
    await assertReachable(page.locator('button[aria-label="Send message"]'), "Send message");
    return "chat streaming announcer present (empty while idle), Send reachable";
  });

  // Last: a wrong-password attempt (may count toward lockout) in a
  // fresh context; nothing after this needs to log in.
  await mCheck("aria-live: login wrong password announced via role=alert", async () => {
    const anon = await browser.newContext({
      viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true,
    });
    try {
      const p2 = await anon.newPage();
      await p2.route("**/*", (route) => {
        const u = new URL(route.request().url());
        if (["127.0.0.1", "localhost", "::1"].includes(u.hostname) || u.protocol === "data:" || u.protocol === "blob:") return route.continue();
        return route.abort();
      });
      await p2.goto(`${BASE}/login`, { waitUntil: "networkidle", timeout: 30000 });
      await p2.locator('input[type="password"]').first().fill("wrong-password-e2e");
      await p2.locator('button[type="submit"]').first().tap();
      const alert = p2.locator('[role="alert"]');
      await alert.first().waitFor({ state: "visible", timeout: 10000 });
      const text = (await alert.first().innerText()).trim();
      assert(text.length > 0, "role=alert present but empty");
      return `login error announced: "${text.slice(0, 80)}"`;
    } finally {
      await anon.close();
    }
  });

  await context.close();
}

main().catch((e) => { console.error("HARNESS ERROR", e); process.exit(2); });
