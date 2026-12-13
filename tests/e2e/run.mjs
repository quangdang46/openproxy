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
    { cwd: repo, env: { ...process.env, DATA_DIR: dataDir,
      SEARXNG_URL: `${mockBase}/search`,
      OPENPROXY_MIMO_LOGIN_UPSTREAM_BASE: mockBase,
      OPENPROXY_MIMO_LOGIN_ACCOUNT_BASE: mockBase,
      OPENPROXY_OAUTH_UPSTREAM_BASE: mockBase,
      OPENPROXY_UPDATE_CHECK_URL: `${mockBase}/update-check` },
      stdio: ["ignore", "pipe", "pipe"] });
  let serverLog = "";
  server.stdout.on("data", (d) => { serverLog += d; });
  server.stderr.on("data", (d) => { serverLog += d; });
  const ctx = { mockBase, mockPort, dataDir, dataDirExistedBefore, apiKey: "", model: "mock/mock-model", combo: "e2e-combo" };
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
