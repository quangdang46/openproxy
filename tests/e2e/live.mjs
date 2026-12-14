#!/usr/bin/env node
// Live end-to-end harness: real Rust server + built web/dist + a REAL
// OpenAI-compatible upstream supplied via env. Unlike run.mjs (mock
// upstreams, offline, CI-safe) this spends real upstream tokens and
// needs a real key, so it is never run by default.
//
// Usage:
//   OPENPROXY_LIVE_BASE_URL=https://provider.example/v1 \
//   OPENPROXY_LIVE_API_KEY=... \
//   OPENPROXY_LIVE_MODEL=<upstream-model-id> \
//   node tests/e2e/live.mjs
//
// Required env:
//   OPENPROXY_LIVE_BASE_URL  upstream base URL, e.g. https://host/v1
//   OPENPROXY_LIVE_API_KEY   upstream API key (never printed; redacted
//                            from all output, incl. server log tail)
//   OPENPROXY_LIVE_MODEL     upstream model id, e.g. xxx
// Optional env:
//   OPENPROXY_LIVE_PREFIX        provider-node prefix (default "live");
//                                models are addressed <prefix>/<model>
//   OPENPROXY_LIVE_RELAY=1       forward 127.0.0.1 -> upstream through a
//                                Node-fetch relay and point the provider
//                                node at the relay. For sandboxes whose
//                                egress proxy breaks Rust/Chrome CONNECT
//                                while Node fetch still works. This
//                                proves the product flow, NOT direct
//                                Rust TLS egress to the upstream.
//   OPENPROXY_LIVE_BROWSER=1     also run the headless-browser check
//                                (needs OPENPROXY_E2E_PLAYWRIGHT_CORE /
//                                OPENPROXY_E2E_CHROMIUM, as in run.mjs)
//   OPENPROXY_LIVE_MAX_TOKENS    default 4000. Reasoning-heavy models
//                                return empty content with
//                                finish_reason=length at e.g. 200.
//   OPENPROXY_LIVE_TIMEOUT_MS    per-request timeout, default 300000
//                                (slow reasoning models: a single direct
//                                call has been seen taking ~70s)
//   OPENPROXY_LIVE_EXPECT        sentinel the model is asked to reply
//                                with (default OPENPROXY_E2E_OK)
//   OPENPROXY_LIVE_SERVER_BIN    server binary (default
//                                target/debug/openproxy-server; build it
//                                first: cargo build -p openproxy-server)
//   OPENPROXY_LIVE_WEB_DIST      web dist dir (default web/dist)
//   OPENPROXY_LIVE_KEEP=1        keep temp DATA_DIR (printed at end)
//
// Exit: 0 all checks pass, 1 any check fails, 2 required env missing
//       (SKIP — deliberately not 0: a missing-key run must never be
//       mistaken for a passing live verification) or harness error.
// Node built-ins only.
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const env = process.env;
const REQUIRED = ["OPENPROXY_LIVE_BASE_URL", "OPENPROXY_LIVE_API_KEY", "OPENPROXY_LIVE_MODEL"];
const missing = REQUIRED.filter((k) => !env[k]?.trim());
if (missing.length) {
  console.log(`SKIP live E2E: missing required env ${missing.join(", ")}`);
  console.log("Set OPENPROXY_LIVE_BASE_URL, OPENPROXY_LIVE_API_KEY and OPENPROXY_LIVE_MODEL");
  console.log("to run against a real OpenAI-compatible provider (see tests/e2e/README.md).");
  console.log("Exiting 2 (not a pass): no live verification was performed.");
  process.exit(2);
}

const UPSTREAM = env.OPENPROXY_LIVE_BASE_URL.trim().replace(/\/+$/, "");
const LIVE_KEY = env.OPENPROXY_LIVE_API_KEY;
const MODEL = env.OPENPROXY_LIVE_MODEL.trim();
const PREFIX = (env.OPENPROXY_LIVE_PREFIX || "live").trim();
const RELAY = env.OPENPROXY_LIVE_RELAY === "1";
const BROWSER = env.OPENPROXY_LIVE_BROWSER === "1";
const MAX_TOKENS = Number(env.OPENPROXY_LIVE_MAX_TOKENS || 4000);
const TIMEOUT_MS = Number(env.OPENPROXY_LIVE_TIMEOUT_MS || 300000);
const EXPECT = env.OPENPROXY_LIVE_EXPECT || "OPENPROXY_E2E_OK";
const PREFIX_MODEL = `${PREFIX}/${MODEL}`;
const COMBO = "live-e2e-combo";
const PROMPT = `Reply with exactly ${EXPECT} and nothing else.`;

// Never print the upstream key (or the generated OpenProxy key): every
// line of output, error detail and server-log tail goes through redact.
let generatedKey = "";
function redact(s) {
  let out = String(s ?? "");
  for (const secret of [LIVE_KEY, generatedKey]) {
    if (secret) out = out.split(secret).join("[REDACTED]");
  }
  return out;
}
const log = (...a) => console.log(redact(a.join(" ")));

// ---------------------------------------------------------------- checks
const results = [];
function check(name, fn) { results.push({ name, fn, status: "pending", detail: "" }); }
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

// ---------------------------------------------------------------- relay
// 127.0.0.1 -> upstream via Node fetch, streaming the response back.
// The provider node's baseUrl becomes http://127.0.0.1:<port><upstream
// path>, so request paths arrive verbatim and are forwarded to the
// upstream origin unchanged (query string included).
function startRelay() {
  const origin = new URL(UPSTREAM).origin;
  const server = http.createServer(async (req, res) => {
    try {
      const chunks = [];
      for await (const c of req) chunks.push(c);
      const body = Buffer.concat(chunks);
      const headers = { ...req.headers };
      delete headers.host; delete headers["content-length"];
      delete headers.connection; delete headers["accept-encoding"];
      const upstream = await fetch(origin + req.url, {
        method: req.method, headers, redirect: "manual",
        signal: AbortSignal.timeout(TIMEOUT_MS),
        body: ["GET", "HEAD"].includes(req.method) || body.length === 0 ? undefined : body,
      });
      const outHeaders = {};
      for (const [k, v] of upstream.headers) {
        if (!["content-length", "content-encoding", "transfer-encoding", "connection"].includes(k)) outHeaders[k] = v;
      }
      res.writeHead(upstream.status, outHeaders);
      if (upstream.body) {
        for await (const chunk of upstream.body) res.write(chunk);
      }
      res.end();
    } catch (e) {
      if (!res.headersSent) res.writeHead(502, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: { message: `live relay: ${redact(e.message || e)}` } }));
    }
  });
  return new Promise((res) => server.listen(0, "127.0.0.1", () => res(server)));
}

// ---------------------------------------------------------------- client
let BASE = "";
const jar = new Map();
function absorbCookies(headers) {
  for (const c of headers.getSetCookie?.() || []) {
    const [pair] = c.split(";"); const i = pair.indexOf("=");
    if (i > 0) { const v = pair.slice(i + 1); if (v) jar.set(pair.slice(0, i), v); else jar.delete(pair.slice(0, i)); }
  }
}
async function req(method, p, { body, headers = {}, cookies = true, redirect = "manual" } = {}) {
  const h = { ...headers };
  if (body !== undefined) h["content-type"] = "application/json";
  if (cookies && jar.size) h.cookie = [...jar].map(([k, v]) => `${k}=${v}`).join("; ");
  const r = await fetch(BASE + p, { method, headers: h, redirect,
    signal: AbortSignal.timeout(TIMEOUT_MS),
    body: body === undefined ? undefined : JSON.stringify(body) });
  absorbCookies(r.headers);
  const text = await r.text();
  let json = null; try { json = JSON.parse(text); } catch { /* html/sse */ }
  return { status: r.status, headers: r.headers, text, json };
}
const bearer = () => ({ authorization: `Bearer ${generatedKey}` });
const chatBody = (extra = {}) => ({
  model: PREFIX_MODEL, max_tokens: MAX_TOKENS,
  messages: [{ role: "user", content: PROMPT }], ...extra,
});
// Concatenate streamed text deltas (chat delta.content, Anthropic
// text_delta, Responses output_text.delta) so a sentinel split across
// chunks still matches; falls back to the raw body.
function sseText(raw) {
  let out = "";
  for (const line of raw.split("\n")) {
    if (!line.startsWith("data:")) continue;
    const data = line.slice(5).trim();
    if (!data || data === "[DONE]") continue;
    try {
      const j = JSON.parse(data);
      out += j.choices?.[0]?.delta?.content || "";
      if (typeof j.delta === "string") out += j.delta;
      else if (j.delta?.text) out += j.delta.text;
      if (j.type === "response.output_text.delta" && typeof j.delta === "string") { /* counted above */ }
    } catch { /* non-JSON data line */ }
  }
  return out || raw;
}
function expectIn(text, what) {
  assert(text.includes(EXPECT),
    `${what}: expected reply containing ${JSON.stringify(EXPECT)}, got ${JSON.stringify(text.slice(0, 300))}` +
    " (empty content + finish_reason=length usually means raise OPENPROXY_LIVE_MAX_TOKENS)");
}

// ---------------------------------------------------------------- main
async function main() {
  const exeSuffix = process.platform === "win32" ? ".exe" : "";
  const bin = env.OPENPROXY_LIVE_SERVER_BIN ||
    path.join(repo, "target", "debug", `openproxy-server${exeSuffix}`);
  const webDist = env.OPENPROXY_LIVE_WEB_DIST || path.join(repo, "web/dist");
  assert(fs.existsSync(bin), `server binary missing at ${bin} — build first: cargo build -p openproxy-server`);
  assert(fs.existsSync(path.join(webDist, "index.html")),
    `web dist missing at ${webDist} — build first: (cd web && pnpm build)`);

  let relay = null, nodeBaseUrl = UPSTREAM;
  if (RELAY) {
    relay = await startRelay();
    nodeBaseUrl = `http://127.0.0.1:${relay.address().port}${new URL(UPSTREAM).pathname.replace(/\/+$/, "")}`;
    log(`relay: provider node baseUrl ${nodeBaseUrl} -> ${UPSTREAM} (Node fetch; direct Rust egress NOT proven)`);
  } else {
    log(`direct: provider node baseUrl ${UPSTREAM}`);
  }
  log(`live E2E: model=${PREFIX_MODEL} max_tokens=${MAX_TOKENS} timeout=${TIMEOUT_MS}ms browser=${BROWSER ? "on" : "off"}`);

  const port = await freePort();
  BASE = `http://127.0.0.1:${port}`;
  const dataRoot = fs.mkdtempSync(path.join(os.tmpdir(), "openproxy-live-e2e-"));
  const dataDir = path.join(dataRoot, "fresh-data");
  const server = spawn(bin, ["--host", "127.0.0.1", "--port", String(port),
    "--web-dist", webDist, "--data-dir", dataDir],
    // Temp cwd, not the repo: translator debug files land under
    // <cwd>/logs/translator and must not dirty the tree (see run.mjs).
    { cwd: dataRoot, env: { ...env, DATA_DIR: dataDir }, stdio: ["ignore", "pipe", "pipe"] });
  let serverLog = "";
  server.stdout.on("data", (d) => { serverLog += d; });
  server.stderr.on("data", (d) => { serverLog += d; });
  const ctx = { nodeBaseUrl };
  try {
    let up = false;
    for (let i = 0; i < 100 && !up; i++) {
      try { const r = await fetch(`${BASE}/health`); up = r.status === 200; } catch { await sleep(200); }
    }
    assert(up, `server did not come up on ${BASE}\n${serverLog.slice(-2000)}`);
    defineChecks(ctx);
    await runChecks();
    if (BROWSER) await browserCheck();
    else log("SKIP browser check (set OPENPROXY_LIVE_BROWSER=1 to enable)");
  } finally {
    server.kill("SIGTERM"); await sleep(300); server.kill("SIGKILL");
    relay?.close();
    if (env.OPENPROXY_LIVE_KEEP) log(`kept DATA_DIR ${dataDir}`);
    else fs.rmSync(dataRoot, { recursive: true, force: true });
    if (results.some((r) => r.status === "fail")) log(`\n--- server log tail ---\n${serverLog.slice(-3000)}`);
  }
  const pass = results.filter((r) => r.status === "pass").length;
  const fail = results.filter((r) => r.status === "fail");
  log(`\nLIVE E2E SUMMARY: ${pass}/${results.length} passed, ${fail.length} failed`);
  for (const f of fail) log(`  FAILED: ${f.name}`);
  process.exit(fail.length ? 1 : 0);
}
async function runChecks() {
  for (const r of results) {
    try {
      r.detail = (await r.fn()) || ""; r.status = "pass";
    } catch (e) {
      r.status = "fail"; r.detail = String(e.message || e);
    }
    log(`${r.status.toUpperCase()} ${r.name}${r.detail ? ` — ${r.detail.split("\n")[0].slice(0, 300)}` : ""}`);
    if (r.status === "fail" && r.detail.includes("\n")) log(r.detail.split("\n").slice(1).join("\n").slice(0, 2000));
  }
}

// ---------------------------------------------------------------- checks
function defineChecks(ctx) {
  check("health: GET /health 200", async () => {
    const r = await req("GET", "/health"); eq(r.status, 200, "status");
  });
  check("auth: login with default password 123456 sets session cookie", async () => {
    const r = await req("POST", "/api/auth/login", { body: { password: "123456" } });
    eq(r.status, 200, `status (body ${r.text.slice(0, 200)})`);
    assert(jar.has("auth_token"), `auth_token cookie missing; jar=${[...jar.keys()]}`);
  });
  check("seed: create API key via POST /api/keys", async () => {
    const r = await req("POST", "/api/keys", { body: { name: "live-e2e-key" } });
    assert([200, 201].includes(r.status), `status ${r.status} ${r.text.slice(0, 200)}`);
    generatedKey = r.json?.key?.key || r.json?.key || r.json?.apiKey || "";
    assert(typeof generatedKey === "string" && generatedKey.length > 8, `no key value in ${r.text.slice(0, 300)}`);
    assert(!r.text.includes(LIVE_KEY), "upstream key leaked in /api/keys response");
  });
  check("seed: create openai-compatible provider node -> upstream", async () => {
    const r = await req("POST", "/api/provider-nodes", { body: { name: "Live E2E", prefix: PREFIX,
      apiType: "chat", baseUrl: ctx.nodeBaseUrl, type: "openai-compatible" } });
    eq(r.status, 201, `status (body ${r.text.slice(0, 200)})`);
    ctx.nodeId = r.json?.node?.id; assert(ctx.nodeId, `node id missing ${r.text.slice(0, 200)}`);
    return ctx.nodeId;
  });
  check("seed: create provider connection (upstream key not in response)", async () => {
    assert(ctx.nodeId, "no nodeId from previous check");
    const r = await req("POST", "/api/providers", { body: { provider: ctx.nodeId,
      name: "Live E2E Key", apiKey: LIVE_KEY, priority: 1 } });
    eq(r.status, 201, `status (body ${r.text.slice(0, 300)})`);
    ctx.connId = r.json?.connection?.id; assert(ctx.connId, `connection id missing ${r.text.slice(0, 200)}`);
    assert(!r.text.includes(LIVE_KEY), "upstream apiKey leaked in connection response");
  });
  check("upstream: POST /api/providers/{id}/test -> valid", async () => {
    assert(ctx.connId, "no connection id from previous check");
    const r = await req("POST", `/api/providers/${ctx.connId}/test`, { body: {} });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    eq(r.json?.valid, true, `valid (body ${r.text.slice(0, 300)})`);
    assert(!r.text.includes(LIVE_KEY), "upstream key leaked in test response");
  });
  check("upstream: POST /api/models/test ok", async () => {
    assert(ctx.nodeId, "no nodeId from previous check");
    const r = await req("POST", "/api/models/test",
      { body: { provider: ctx.nodeId, model: PREFIX_MODEL } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    assert(r.json?.ok === true || r.json?.success === true || r.json?.valid === true,
      `expected ok/success/valid true, got ${r.text.slice(0, 300)}`);
    assert(!r.text.includes(LIVE_KEY), "upstream key leaked in models/test response");
    return r.text.slice(0, 160);
  });
  check("seed: create combo over live model", async () => {
    const r = await req("POST", "/api/combos", { body: { name: COMBO, models: [PREFIX_MODEL] } });
    assert([200, 201].includes(r.status), `status ${r.status} ${r.text.slice(0, 300)}`);
    const g = await req("GET", "/api/combos"); eq(g.status, 200, "GET combos");
    assert(JSON.stringify(g.json).includes(COMBO), "combo not listed");
  });
  check("v1: GET /v1/models lists <prefix>/<model>", async () => {
    const r = await req("GET", "/v1/models", { headers: bearer(), cookies: false });
    eq(r.status, 200, `status ${r.text.slice(0, 200)}`);
    const ids = (r.json?.data || []).map((m) => m.id);
    assert(ids.includes(PREFIX_MODEL), `${PREFIX_MODEL} not in ${JSON.stringify(ids).slice(0, 400)}`);
    assert(!r.text.includes(LIVE_KEY), "upstream key leaked in /v1/models");
    return ids.filter((i) => i.startsWith(`${PREFIX}/`) || i === COMBO).join(",");
  });
  check("v1: chat completions non-stream returns sentinel", async () => {
    const r = await req("POST", "/v1/chat/completions",
      { headers: bearer(), cookies: false, body: chatBody() });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    expectIn(r.json?.choices?.[0]?.message?.content || "", "chat content");
    return `finish=${r.json?.choices?.[0]?.finish_reason}`;
  });
  check("v1: chat completions SSE stream returns sentinel + [DONE]", async () => {
    const r = await req("POST", "/v1/chat/completions",
      { headers: bearer(), cookies: false, body: chatBody({ stream: true }) });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    expectIn(sseText(r.text), "chat stream");
    assert(r.text.includes("[DONE]"), "missing [DONE]");
  });
  check("v1: chat via combo name returns sentinel", async () => {
    const r = await req("POST", "/v1/chat/completions",
      { headers: bearer(), cookies: false, body: chatBody({ model: COMBO }) });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    expectIn(r.json?.choices?.[0]?.message?.content || "", "combo chat content");
  });
  check("v1: tool-calling returns get_weather(Hanoi)", async () => {
    const r = await req("POST", "/v1/chat/completions", { headers: bearer(), cookies: false,
      body: chatBody({
        messages: [{ role: "user", content: "What is the weather in Hanoi? Use the get_weather tool." }],
        tools: [{ type: "function", function: { name: "get_weather",
          description: "Get the current weather for a location",
          parameters: { type: "object", properties: { location: { type: "string" } },
            required: ["location"] } } }],
        tool_choice: "auto",
      }) });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    const calls = r.json?.choices?.[0]?.message?.tool_calls || [];
    const call = calls.find((c) => c.function?.name === "get_weather");
    assert(call, `no get_weather tool_call in ${r.text.slice(0, 400)}`);
    assert(String(call.function.arguments || "").includes("Hanoi"),
      `tool arguments missing Hanoi: ${call.function.arguments}`);
    return `get_weather(${call.function.arguments})`;
  });
  check("v1: POST /v1/responses returns sentinel", async () => {
    const r = await req("POST", "/v1/responses", { headers: bearer(), cookies: false,
      body: { model: PREFIX_MODEL, input: PROMPT, max_output_tokens: MAX_TOKENS } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    if (r.json?.status) eq(r.json.status, "completed", "responses status");
    expectIn(JSON.stringify(r.json), "responses body");
  });
  check("v1: POST /v1/messages (Anthropic shape) returns sentinel", async () => {
    const r = await req("POST", "/v1/messages",
      { headers: { ...bearer(), "anthropic-version": "2023-06-01" }, cookies: false,
        body: { model: PREFIX_MODEL, max_tokens: MAX_TOKENS,
          messages: [{ role: "user", content: PROMPT }] } });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    eq(r.json?.type, "message", "type");
    expectIn(JSON.stringify(r.json?.content || ""), "messages content");
  });
  check("api: POST /api/dashboard/chat/completions stream (cookie) returns sentinel", async () => {
    const r = await req("POST", "/api/dashboard/chat/completions", { body: chatBody({ stream: true }) });
    eq(r.status, 200, `status ${r.text.slice(0, 300)}`);
    expectIn(sseText(r.text), "dashboard chat stream");
  });
  check("api: GET /api/usage/stats records requests, no key leak", async () => {
    const r = await req("GET", "/api/usage/stats");
    eq(r.status, 200, `status ${r.text.slice(0, 200)}`);
    const total = r.json?.totalRequests ?? r.json?.total_requests ?? r.json?.requests;
    assert(typeof total === "number" && total > 0,
      `expected recorded requests > 0, got total=${JSON.stringify(total)} body ${r.text.slice(0, 300)}`);
    assert(!r.text.includes(LIVE_KEY), "upstream key leaked in usage stats");
    return `totalRequests=${total}`;
  });
  check("api: GET /api/providers lists live connection, no key leak", async () => {
    const r = await req("GET", "/api/providers");
    eq(r.status, 200, `status ${r.text.slice(0, 200)}`);
    assert((r.json?.connections || []).some((c) => c.id === ctx.connId),
      `live connection not listed: ${r.text.slice(0, 300)}`);
    assert(!r.text.includes(LIVE_KEY), "upstream key leaked in providers list");
  });
  // Round 14 matrix gap-fill: key-access enforcement + usage logs on
  // the live path (both also pass in mock mode).
  // /v1/models serves unknown keys by oracle design; chat enforces.
  // Rejected before upstream, so this spends no live tokens.
  check("v1: unknown API key rejected on chat (no upstream spend)", async () => {
    const r = await req("POST", "/v1/chat/completions", { headers: { authorization: "Bearer sk-live-e2e-not-a-key" },
      cookies: false, body: chatBody() });
    assert([401, 403].includes(r.status), `status ${r.status} ${r.text.slice(0, 160)}`);
    assert(!r.text.includes(LIVE_KEY), "upstream key leaked in rejection");
  });
  check("api: GET /api/usage/request-logs + /api/keys, no upstream key leak", async () => {
    const logs = await req("GET", "/api/usage/request-logs");
    eq(logs.status, 200, `request-logs ${logs.text.slice(0, 160)}`);
    assert(!logs.text.includes(LIVE_KEY), "upstream key leaked in request logs");
    const keys = await req("GET", "/api/keys");
    eq(keys.status, 200, `keys ${keys.text.slice(0, 160)}`);
    assert(Array.isArray(keys.json?.keys) && keys.json.keys.length >= 1, "seeded key not listed");
    assert(!keys.text.includes(LIVE_KEY), "upstream key leaked in keys list");
  });
  const pages = ["/", "/login", "/dashboard", "/dashboard/providers",
    "/dashboard/combos", "/dashboard/usage"];
  check(`web: FE pages 200 + html (${pages.join(" ")})`, async () => {
    for (const page of pages) {
      const r = await req("GET", page, { redirect: "follow" });
      eq(r.status, 200, `${page} status (${r.text.slice(0, 160)})`);
      assert(/<html|<!doctype/i.test(r.text), `${page} not html: ${r.text.slice(0, 160)}`);
      assert(!r.text.includes(LIVE_KEY), `upstream key leaked in ${page}`);
    }
    return `${pages.length} pages ok`;
  });
}

// ---------------------------------------------------------------- browser
// Same contract as run.mjs: playwright-core + Chromium kept outside the
// repo, localhost-only network, fail on console errors or >=400
// /api//v1 responses; additionally assert the live provider shows up.
async function browserCheck() {
  const name = "browser: login + navigate dashboard pages, live provider visible";
  let chromium = null, how = "";
  const candidates = [env.OPENPROXY_E2E_PLAYWRIGHT_CORE, "playwright-core", "playwright"].filter(Boolean);
  const { createRequire } = await import("node:module");
  const require_ = createRequire(import.meta.url);
  for (const c of candidates) {
    try { ({ chromium } = require_(c)); how = c; break; } catch { /* next */ }
    try { ({ chromium } = await import(c)); how = c; break; } catch { /* next */ }
  }
  if (!chromium) {
    results.push({ name, status: "fail",
      detail: "OPENPROXY_LIVE_BROWSER=1 but playwright-core not importable; set OPENPROXY_E2E_PLAYWRIGHT_CORE (see README)" });
    log(`FAIL ${name} — playwright-core not importable`);
    return;
  }
  let browser;
  try {
    browser = await chromium.launch({
      executablePath: env.OPENPROXY_E2E_CHROMIUM || undefined,
      args: ["--no-sandbox", "--no-proxy-server"] });
  } catch (e) {
    results.push({ name, status: "fail", detail: String(e.message).slice(0, 500) });
    log(`FAIL ${name} — launch: ${String(e.message).split("\n")[0].slice(0, 200)}`);
    return;
  }
  const page = await browser.newPage();
  const consoleErrors = [], badResponses = [], externalBlocked = [];
  await page.route("**/*", (route) => {
    const u = new URL(route.request().url());
    if (["127.0.0.1", "localhost", "::1"].includes(u.hostname) || u.protocol === "data:" || u.protocol === "blob:") return route.continue();
    externalBlocked.push(route.request().url());
    return route.abort();
  });
  page.on("console", (m) => { if (m.type() === "error") consoleErrors.push(m.text()); });
  page.on("pageerror", (e) => consoleErrors.push(`pageerror: ${e.message} @ ${page.url()}`));
  page.on("response", (r) => { if (r.status() >= 400) badResponses.push(`${r.status()} ${r.url()}`); });
  try {
    await page.goto(`${BASE}/login`, { waitUntil: "networkidle", timeout: 30000 });
    const pw = page.locator('input[type="password"]').first();
    await pw.waitFor({ timeout: 10000 });
    await pw.fill("123456");
    await page.locator('button[type="submit"], button:has-text("Login"), button:has-text("Sign in")').first().click();
    await page.waitForURL(/dashboard/, { timeout: 15000 });
    const visited = ["/dashboard"];
    let providersText = "";
    for (const p of ["/dashboard/providers", "/dashboard/combos", "/dashboard/usage",
                     "/dashboard/cli-tools", "/dashboard/translator"]) {
      await page.goto(BASE + p, { waitUntil: "networkidle", timeout: 30000 });
      visited.push(p);
      const text = await page.locator("body").innerText();
      assert(text.trim().length > 20, `${p} rendered near-empty body`);
      assert(!text.includes(LIVE_KEY), `upstream key visible on ${p}`);
      if (p === "/dashboard/providers") providersText = text;
    }
    assert(providersText.includes("Live E2E") || providersText.includes(PREFIX),
      `live provider not visible on /dashboard/providers: ${providersText.slice(0, 300)}`);
    const apiBad = badResponses.filter((b) => b.includes("/api/") || b.includes("/v1"));
    assert(apiBad.length === 0, `bad API responses: ${apiBad.join("; ")}`);
    const realConsoleErrors = consoleErrors.filter(
      (e) => !(externalBlocked.length && e.includes("Failed to load resource")));
    assert(realConsoleErrors.length === 0, `console errors: ${realConsoleErrors.slice(0, 5).join("; ")}`);
    results.push({ name, status: "pass",
      detail: `via ${how}; visited ${visited.join(", ")}; externalBlocked=${externalBlocked.length}` });
    log(`PASS ${name} — visited ${visited.length} pages`);
  } catch (e) {
    const bodyText = await page.locator("body").innerText().catch(() => "");
    results.push({ name, status: "fail",
      detail: `${e.message}\nurl: ${page.url()}\nbody: ${bodyText.slice(0, 400)}\nconsole: ${consoleErrors.slice(0, 5).join("; ")}\nbad: ${badResponses.slice(0, 8).join("; ")}` });
    log(`FAIL ${name} — ${String(e.message).split("\n")[0].slice(0, 250)}`);
  } finally { await browser.close(); }
}

main().catch((e) => { console.error(redact(`HARNESS ERROR ${e.stack || e}`)); process.exit(2); });
