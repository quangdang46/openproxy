#!/usr/bin/env node
/**
 * perf-guard.mjs — p95 regression guard for the hot endpoints.
 *
 * Boots the server binary against a throwaway DATA_DIR (or attaches
 * to --base-url), spins up an in-process mock OpenAI-compatible
 * upstream, seeds one provider node + connection + API key through
 * the real dashboard API, then measures sequential (concurrency 1)
 * latency for a small set of hot endpoints after warmup.
 *
 * Methodology (round 54): measured requests go through a raw
 * node:http client with an explicit `Accept-Encoding: gzip` (the
 * wire path real browser/SDK clients take), counting wire bytes
 * without decompressing or JSON-parsing the body. Client-side
 * decompress+parse of the ~513 KB decoded /v1/models body cost
 * ~11 ms of the ~14 ms fetch-observed median in round-54 probing,
 * dwarfing the ~2 ms cached handler+transfer this guard exists to
 * watch; excluding it keeps the numbers about the gateway, not
 * the measurement client. The seeded connection also gets
 * `providerSpecificData.enabledModels: ["mock-model"]` via
 * PUT /api/providers/{id}: without it, a compatible-node
 * connection makes every /v1/models build consult the upstream
 * /models endpoint, which bypasses the exact-key body cache
 * entirely (crates/server/src/v1_models_cache.rs `cacheable`), so
 * earlier baselines measured an uncached rebuild + upstream fetch
 * (~48 ms p50) under a "cached model catalog" label and could not
 * catch a lost-cache regression. With enabledModels the cache
 * engages, as it does for static-catalog providers in production.
 * Wire bytes are recorded per endpoint and guarded too (see
 * below), so losing the precompressed gzip variant trips the
 * guard even when loopback latency barely moves:
 *
 *   GET  /api/health            public liveness
 *   GET  /api/version           stale-while-revalidate version feed
 *   GET  /api/settings          dashboard settings
 *   GET  /api/providers         dashboard provider list
 *   GET  /v1/models             cached model catalog (API-key auth)
 *   POST /v1/chat/completions   non-streaming, mock upstream
 *   POST /v1/chat/completions   streaming (full SSE body read)
 *   GET  /api/usage/stats       usage aggregation (after the chats,
 *                               so it aggregates real rows)
 *
 * Sequential measurement is deliberate: this is a regression guard
 * for per-request handler cost, not a load test (throughput under
 * concurrency is mock-upstream-bound and far noisier). Each
 * endpoint is measured in --rounds interleaved rounds (default 7)
 * and the reported p50/p95/p99 are the medians of the per-round
 * values, so a CPU burst from neighbouring work on a shared host
 * (which otherwise inflates a single p95 by an order of
 * magnitude) cannot by itself move the result. Each
 * endpoint's p95 is compared against scripts/perf-baseline.json;
 * the pass threshold is
 *
 *   max(baselineP95 * p95Multiplier, baselineP95 + p95FloorMs)
 *       * toleranceScale
 *
 * The multiplier + absolute floor are intentionally generous so
 * shared-CPU sandbox/CI noise does not flake the guard, while a
 * genuine order-of-magnitude handler regression still trips it.
 * Error rate (non-200 or transport failure) must stay at or below
 * maxErrorRate. Wire bytes must stay at or below
 * max(baselineWireBytes * 4, baselineWireBytes + 64 KiB): generous
 * enough for catalog growth, tight enough to catch a lost gzip
 * variant (/v1/models 15 KB -> 513 KB is 33x). A measured
 * endpoint missing from the baseline (or vice versa), or a
 * baseline entry without wireBytes, is a failure: update the
 * baseline deliberately.
 *
 * Usage:
 *   node scripts/perf-guard.mjs [--json] [--update-baseline]
 *       [--bin <path>] [--base-url <url>] [--baseline <path>]
 *       [--samples <n>] [--warmup <n>] [--rounds <n>]
 *       [--tolerance-scale <x>]
 * Env:
 *   OPENPROXY_PERF_BIN             server binary (default:
 *                                  target/release/openproxy-server,
 *                                  else target/debug/...)
 *   OPENPROXY_PERF_BASE_URL        measure an already-running server
 *                                  instead of spawning one. NOTE:
 *                                  seeding still runs, so this
 *                                  creates a perf-* provider node,
 *                                  connection, and API key on that
 *                                  server; use a throwaway instance.
 *   OPENPROXY_PERF_PASSWORD        dashboard password for login
 *                                  (default: the fresh-install
 *                                  default, as in tests/e2e/run.mjs)
 *   OPENPROXY_PERF_TOLERANCE_SCALE multiplies every p95 threshold;
 *                                  < 1 tightens (e.g. 0.01 proves
 *                                  the guard can fail), > 1 loosens
 *                                  on a known-noisy host.
 * Exit: 0 within tolerance (or baseline updated), 1 regression /
 * error-rate / baseline drift, 2 usage or setup failure.
 * Node built-ins only; no network beyond loopback.
 */
import { spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const round2 = (x) => Math.round(x * 100) / 100;
const round4 = (x) => Math.round(x * 10000) / 10000;

// ------------------------------------------------------------------ args
const opts = {
  json: false,
  updateBaseline: false,
  bin: process.env.OPENPROXY_PERF_BIN || null,
  baseUrl: process.env.OPENPROXY_PERF_BASE_URL || null,
  baseline: path.join(ROOT, "scripts", "perf-baseline.json"),
  samples: null,
  warmup: null,
  rounds: 7,
  toleranceScale: Number(process.env.OPENPROXY_PERF_TOLERANCE_SCALE || 1),
  password: process.env.OPENPROXY_PERF_PASSWORD || "123456",
};
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  const a = argv[i];
  const next = () => {
    const v = argv[++i];
    if (v === undefined) throw new Error(`${a} needs a value`);
    return v;
  };
  if (a === "--json") opts.json = true;
  else if (a === "--update-baseline") opts.updateBaseline = true;
  else if (a === "--bin") opts.bin = next();
  else if (a === "--base-url") opts.baseUrl = next();
  else if (a === "--baseline") opts.baseline = path.resolve(next());
  else if (a === "--samples") opts.samples = Number(next());
  else if (a === "--warmup") opts.warmup = Number(next());
  else if (a === "--rounds") opts.rounds = Number(next());
  else if (a === "--tolerance-scale") opts.toleranceScale = Number(next());
  else if (a === "--help" || a === "-h") {
    console.log(
      "usage: node scripts/perf-guard.mjs [--json] [--update-baseline] " +
        "[--bin <path>] [--base-url <url>] [--baseline <path>] " +
        "[--samples <n>] [--warmup <n>] [--rounds <n>] " +
        "[--tolerance-scale <x>]",
    );
    process.exit(0);
  } else {
    console.error(`unknown argument: ${a}`);
    process.exit(2);
  }
}
for (const [name, v] of [
  ["--samples", opts.samples],
  ["--warmup", opts.warmup],
  ["--rounds", opts.rounds],
  ["--tolerance-scale", opts.toleranceScale],
]) {
  if (v !== null && !(Number.isFinite(v) && v > 0)) {
    console.error(`${name} must be a positive number, got ${v}`);
    process.exit(2);
  }
}
if (opts.samples !== null) opts.samples = Math.floor(opts.samples);
if (opts.warmup !== null) opts.warmup = Math.floor(opts.warmup);
opts.rounds = Math.floor(opts.rounds);

// ------------------------------------------------------------- mock upstream
function startMock() {
  const server = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const c of req) chunks.push(c);
    let body = {};
    try {
      body = JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}");
    } catch {
      /* non-JSON: treated as empty */
    }
    const json = (code, obj) => {
      res.writeHead(code, { "content-type": "application/json" });
      res.end(JSON.stringify(obj));
    };
    const p = new URL(req.url, "http://mock").pathname;
    if (p.endsWith("/chat/completions") && req.method === "POST") {
      if (body.stream) {
        const chunk = (content, finish = null) =>
          "data: " +
          JSON.stringify({
            id: "chatcmpl-perf",
            object: "chat.completion.chunk",
            created: 1700000000,
            model: body.model || "mock-model",
            choices: [
              {
                index: 0,
                delta: content ? { role: "assistant", content } : {},
                finish_reason: finish,
              },
            ],
          }) +
          "\n\n";
        res.writeHead(200, {
          "content-type": "text/event-stream",
          "cache-control": "no-cache",
        });
        res.end(chunk("Hello from mock") + chunk("", "stop") + "data: [DONE]\n\n");
        return;
      }
      return json(200, {
        id: "chatcmpl-perf",
        object: "chat.completion",
        created: 1700000000,
        model: body.model || "mock-model",
        choices: [
          {
            index: 0,
            message: { role: "assistant", content: "Hello from mock" },
            finish_reason: "stop",
          },
        ],
        usage: { prompt_tokens: 5, completion_tokens: 3, total_tokens: 8 },
      });
    }
    if (p.endsWith("/models") && req.method === "GET") {
      return json(200, {
        object: "list",
        data: [{ id: "mock-model", object: "model" }],
      });
    }
    return json(404, { error: `mock: no route ${req.method} ${p}` });
  });
  return new Promise((resolve) =>
    server.listen(0, "127.0.0.1", () =>
      resolve({ server, base: `http://127.0.0.1:${server.address().port}` }),
    ),
  );
}

async function freePort() {
  return new Promise((resolve, reject) => {
    const s = http.createServer();
    s.listen(0, "127.0.0.1", () => {
      const p = s.address().port;
      s.close(() => resolve(p));
    });
    s.on("error", reject);
  });
}

// ------------------------------------------------------------------ client
let BASE = "";
const jar = new Map();
async function req(method, p, { body, headers = {}, cookies = true } = {}) {
  const h = { ...headers };
  if (body !== undefined) h["content-type"] = "application/json";
  if (cookies && jar.size)
    h.cookie = [...jar].map(([k, v]) => `${k}=${v}`).join("; ");
  const r = await fetch(BASE + p, {
    method,
    headers: h,
    redirect: "manual",
    signal: AbortSignal.timeout(15000),
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  for (const c of r.headers.getSetCookie?.() || []) {
    const [pair] = c.split(";");
    const i = pair.indexOf("=");
    if (i > 0) {
      const v = pair.slice(i + 1);
      if (v) jar.set(pair.slice(0, i), v);
      else jar.delete(pair.slice(0, i));
    }
  }
  const text = await r.text();
  let json = null;
  try {
    json = JSON.parse(text);
  } catch {
    /* SSE / plain text */
  }
  return { status: r.status, text, json };
}

function expect(cond, msg) {
  if (!cond) throw new Error(msg);
}

// -------------------------------------------------------- measured client
// Raw node:http, keep-alive (matching fetch's connection reuse),
// explicit gzip, wire bytes counted, body neither decompressed
// nor parsed (see methodology note at the top). Only a short head
// snippet is retained, for warmup failure messages.
const measureAgent = new http.Agent({ keepAlive: true, maxSockets: 1 });
function measureReq(method, p, { body, headers = {}, cookies = true } = {}) {
  return new Promise((resolve, reject) => {
    const h = { "accept-encoding": "gzip", ...headers };
    let payload;
    if (body !== undefined) {
      payload = JSON.stringify(body);
      h["content-type"] = "application/json";
      h["content-length"] = Buffer.byteLength(payload);
    }
    if (cookies && jar.size)
      h.cookie = [...jar].map(([k, v]) => `${k}=${v}`).join("; ");
    const r = http.request(
      BASE + p,
      { method, headers: h, agent: measureAgent, timeout: 15000 },
      (res) => {
        let wireBytes = 0;
        let head = "";
        res.on("data", (c) => {
          wireBytes += c.length;
          if (head.length < 200) head += c.toString("utf8", 0, 200);
        });
        res.on("end", () =>
          resolve({
            status: res.statusCode,
            text: head.slice(0, 200),
            wireBytes,
            contentEncoding: res.headers["content-encoding"] || "identity",
          }),
        );
      },
    );
    r.on("timeout", () => r.destroy(new Error(`timeout: ${method} ${p}`)));
    r.on("error", reject);
    r.end(payload);
  });
}

// -------------------------------------------------------------- measurement
/** Nearest-rank percentile of an ascending-sorted array. */
function percentile(sorted, p) {
  const idx = Math.min(
    sorted.length - 1,
    Math.max(0, Math.ceil((p / 100) * sorted.length) - 1),
  );
  return sorted[idx];
}

async function warmup(name, count, fn) {
  for (let i = 0; i < count; i++) {
    const r = await fn();
    expect(
      r.status === 200,
      `warmup ${name}: status ${r.status} ${r.text.slice(0, 200)}`,
    );
  }
}

/** One measurement block (one round) for one endpoint. */
async function measureBlock(samples, fn) {
  const latencies = [];
  let errors = 0;
  let wireBytes = 0;
  let contentEncoding = "identity";
  for (let i = 0; i < samples; i++) {
    const t0 = performance.now();
    try {
      const r = await fn();
      latencies.push(performance.now() - t0);
      wireBytes = r.wireBytes;
      contentEncoding = r.contentEncoding;
      if (r.status !== 200) errors++;
    } catch {
      latencies.push(performance.now() - t0);
      errors++;
    }
  }
  latencies.sort((a, b) => a - b);
  return {
    samples,
    errors,
    // Last response wire size + encoding: explains latency on
    // large-body endpoints (e.g. the /v1/models catalog, ~15 KB
    // gzip vs ~513 KB identity) and is part of the pass/fail
    // comparison (lost-gzip guard, see top).
    wireBytes,
    contentEncoding,
    errorRate: round4(errors / samples),
    p50Ms: round2(percentile(latencies, 50)),
    p95Ms: round2(percentile(latencies, 95)),
    p99Ms: round2(percentile(latencies, 99)),
    maxMs: round2(latencies[latencies.length - 1]),
  };
}

/** Median of the per-round stats; error rate over all samples. */
function aggregate(blocks) {
  const median = (key) => {
    const v = blocks.map((b) => b[key]).sort((a, b) => a - b);
    const mid = Math.floor(v.length / 2);
    return round2(v.length % 2 ? v[mid] : (v[mid - 1] + v[mid]) / 2);
  };
  const samples = blocks.reduce((n, b) => n + b.samples, 0);
  const errors = blocks.reduce((n, b) => n + b.errors, 0);
  return {
    samples,
    rounds: blocks.length,
    errors,
    wireBytes: blocks[blocks.length - 1].wireBytes,
    contentEncoding: blocks[blocks.length - 1].contentEncoding,
    errorRate: round4(errors / samples),
    p50Ms: median("p50Ms"),
    p95Ms: median("p95Ms"),
    p99Ms: median("p99Ms"),
    maxMs: Math.max(...blocks.map((b) => b.maxMs)),
  };
}

// -------------------------------------------------------------------- main
async function main() {
  const exeSuffix = process.platform === "win32" ? ".exe" : "";
  let bin = opts.bin ? path.resolve(opts.bin) : null;
  let profile = "custom";
  if (!bin && !opts.baseUrl) {
    for (const prof of ["release", "debug"]) {
      const candidate = path.join(
        ROOT,
        "target",
        prof,
        `openproxy-server${exeSuffix}`,
      );
      if (fs.existsSync(candidate)) {
        bin = candidate;
        profile = prof;
        break;
      }
    }
    if (!bin) {
      console.error(
        "no server binary found (target/release or target/debug); " +
          "build one (cargo build --release -p openproxy-server), " +
          "pass --bin, or measure a running server with --base-url",
      );
      return 2;
    }
  } else if (bin) {
    profile = bin.includes(`${path.sep}release${path.sep}`)
      ? "release"
      : bin.includes(`${path.sep}debug${path.sep}`)
        ? "debug"
        : "custom";
    if (!opts.baseUrl && !fs.existsSync(bin)) {
      console.error(`--bin ${bin} does not exist`);
      return 2;
    }
  }

  let baseline = null;
  if (fs.existsSync(opts.baseline)) {
    try {
      baseline = JSON.parse(fs.readFileSync(opts.baseline, "utf8"));
    } catch (e) {
      console.error(`baseline ${opts.baseline} is not valid JSON: ${e.message}`);
      return 2;
    }
  } else if (!opts.updateBaseline) {
    console.error(
      `no baseline at ${opts.baseline}; create one with --update-baseline`,
    );
    return 2;
  }

  const mock = await startMock();
  let server = null;
  let serverLog = "";
  let dataRoot = null;
  try {
    if (opts.baseUrl) {
      BASE = opts.baseUrl.replace(/\/$/, "");
    } else {
      const port = await freePort();
      BASE = `http://127.0.0.1:${port}`;
      dataRoot = fs.mkdtempSync(path.join(os.tmpdir(), "openproxy-perf-"));
      const dataDir = path.join(dataRoot, "data");
      const webDist = path.join(ROOT, "web", "dist");
      server = spawn(
        bin,
        [
          "--host",
          "127.0.0.1",
          "--port",
          String(port),
          "--data-dir",
          dataDir,
          ...(fs.existsSync(path.join(webDist, "index.html"))
            ? ["--web-dist", webDist]
            : []),
        ],
        {
          cwd: ROOT,
          env: {
            ...process.env,
            DATA_DIR: dataDir,
            // Loopback-only measurement: no update-feed or catalog
            // sync traffic may leak into the timings (or the network).
            OPENPROXY_UPDATE_CHECK: "0",
            OPENPROXY_CATALOG_AUTO_SYNC: "0",
            OPENPROXY_ACCESS_LOG: "0",
          },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      server.stdout.on("data", (d) => (serverLog += d));
      server.stderr.on("data", (d) => (serverLog += d));
    }

    let up = false;
    for (let i = 0; i < 100 && !up; i++) {
      if (server && server.exitCode !== null) break;
      try {
        const r = await fetch(`${BASE}/api/health`, {
          signal: AbortSignal.timeout(2000),
        });
        up = r.status === 200;
        await r.text();
      } catch {
        await sleep(200);
      }
    }
    expect(
      up,
      `server did not answer GET /api/health on ${BASE}` +
        (serverLog ? `\nserver log tail:\n${serverLog.slice(-2000)}` : ""),
    );

    // ------------------------------------------------------------ seed
    const login = await req("POST", "/api/auth/login", {
      body: { password: opts.password },
    });
    expect(
      login.status === 200 && jar.has("auth_token"),
      `login failed: status ${login.status} ${login.text.slice(0, 200)} ` +
        "(set OPENPROXY_PERF_PASSWORD if this instance has a password set)",
    );
    const suffix = crypto.randomBytes(3).toString("hex");
    const keyRes = await req("POST", "/api/keys", {
      body: { name: `perf-guard-${suffix}` },
    });
    expect(
      [200, 201].includes(keyRes.status),
      `POST /api/keys: status ${keyRes.status} ${keyRes.text.slice(0, 200)}`,
    );
    const apiKey =
      keyRes.json?.key?.key || keyRes.json?.key || keyRes.json?.apiKey || "";
    expect(
      typeof apiKey === "string" && apiKey.length > 8,
      `no API key value in POST /api/keys response ${keyRes.text.slice(0, 200)}`,
    );
    const nodeRes = await req("POST", "/api/provider-nodes", {
      body: {
        name: `Perf Guard ${suffix}`,
        prefix: `perf${suffix}`,
        apiType: "chat",
        baseUrl: `${mock.base}/v1`,
        type: "openai-compatible",
      },
    });
    expect(
      nodeRes.status === 201 && nodeRes.json?.node?.id,
      `POST /api/provider-nodes: status ${nodeRes.status} ${nodeRes.text.slice(0, 200)}`,
    );
    const nodeId = nodeRes.json.node.id;
    const connRes = await req("POST", "/api/providers", {
      body: {
        provider: nodeId,
        name: `Perf Guard Key ${suffix}`,
        apiKey: "perf-mock-upstream-key",
        priority: 1,
      },
    });
    expect(
      connRes.status === 201 && connRes.json?.connection?.id,
      `POST /api/providers: status ${connRes.status} ${connRes.text.slice(0, 200)}`,
    );
    // Explicit enabledModels suppresses the compatible-node
    // upstream /models fetch, so /v1/models is cacheable and the
    // measurement below hits the exact-key body cache instead of
    // an uncached rebuild per request (see methodology note at
    // the top). Create drops providerSpecificData for compatible
    // nodes (psd is reset from the node row), so set it via the
    // update route, which merges psd. Fail setup if it does not
    // stick: silently measuring the bypass path is the bug this
    // guards against.
    const connId = connRes.json.connection.id;
    const putRes = await req("PUT", `/api/providers/${connId}`, {
      body: { providerSpecificData: { enabledModels: ["mock-model"] } },
    });
    expect(
      putRes.status === 200 &&
        putRes.json?.connection?.providerSpecificData?.enabledModels?.includes(
          "mock-model",
        ),
      `PUT /api/providers/${connId} enabledModels: status ${putRes.status} ` +
        putRes.text.slice(0, 200),
    );
    const model = `${nodeId}/mock-model`;
    const bearer = { authorization: `Bearer ${apiKey}` };
    const chatBody = (stream) => ({
      model,
      stream,
      messages: [{ role: "user", content: "ping" }],
    });

    // --------------------------------------------------------- measure
    // Usage stats last: by then the chat samples have written usage
    // rows for it to aggregate.
    const plan = [
      ["GET /api/health", 24, 5, () => measureReq("GET", "/api/health", { cookies: false })],
      ["GET /api/version", 24, 5, () => measureReq("GET", "/api/version")],
      ["GET /api/settings", 24, 5, () => measureReq("GET", "/api/settings")],
      ["GET /api/providers", 24, 5, () => measureReq("GET", "/api/providers")],
      [
        "GET /v1/models",
        24,
        5,
        () => measureReq("GET", "/v1/models", { headers: bearer, cookies: false }),
      ],
      [
        "POST /v1/chat/completions",
        24,
        5,
        () =>
          measureReq("POST", "/v1/chat/completions", {
            headers: bearer,
            cookies: false,
            body: chatBody(false),
          }),
      ],
      [
        "POST /v1/chat/completions (stream)",
        16,
        3,
        () =>
          measureReq("POST", "/v1/chat/completions", {
            headers: bearer,
            cookies: false,
            body: chatBody(true),
          }),
      ],
      ["GET /api/usage/stats", 24, 5, () => measureReq("GET", "/api/usage/stats")],
    ];
    for (const [name, , warmupCount, fn] of plan) {
      await warmup(name, opts.warmup ?? warmupCount, fn);
    }
    // Interleaved rounds: a host CPU burst lands in at most one
    // round per endpoint, and the median discards it.
    const blocks = Object.fromEntries(plan.map(([name]) => [name, []]));
    for (let round = 0; round < opts.rounds; round++) {
      for (const [name, samples, , fn] of plan) {
        blocks[name].push(await measureBlock(opts.samples ?? samples, fn));
      }
    }
    const measured = Object.fromEntries(
      Object.entries(blocks).map(([name, b]) => [name, aggregate(b)]),
    );

    // --------------------------------------------------------- baseline
    const tolerance = {
      p95Multiplier: baseline?.tolerance?.p95Multiplier ?? 3,
      p95FloorMs: baseline?.tolerance?.p95FloorMs ?? 40,
      maxErrorRate: baseline?.tolerance?.maxErrorRate ?? 0.01,
    };

    if (opts.updateBaseline) {
      const next = {
        version: 1,
        generatedAt: new Date().toISOString(),
        environment: {
          platform: `${process.platform}/${process.arch}`,
          node: process.version,
          binary: opts.baseUrl
            ? `external (${BASE})`
            : path.relative(ROOT, bin),
          profile: opts.baseUrl ? "external" : profile,
          concurrency: 1,
          rounds: opts.rounds,
          note:
            "Sequential per-request latency vs in-process mock upstream; " +
            "raw node:http client, explicit Accept-Encoding: gzip, wire " +
            "bytes counted, body not decompressed/parsed; seeded " +
            "connection has enabledModels so /v1/models hits the body " +
            "cache. Regenerate on a quiet host and review the diff " +
            "before committing.",
        },
        tolerance,
        endpoints: Object.fromEntries(
          Object.entries(measured).map(([name, m]) => [
            name,
            {
              p50Ms: m.p50Ms,
              p95Ms: m.p95Ms,
              p99Ms: m.p99Ms,
              errorRate: m.errorRate,
              samples: m.samples,
              wireBytes: m.wireBytes,
              contentEncoding: m.contentEncoding,
            },
          ]),
        ),
      };
      fs.writeFileSync(opts.baseline, JSON.stringify(next, null, 2) + "\n");
      if (opts.json) {
        console.log(JSON.stringify({ updated: opts.baseline, ...next }, null, 2));
      } else {
        printTable(measured, null);
        console.log(
          `perf-guard: baseline written to ${path.relative(ROOT, opts.baseline)} ` +
            `(${Object.keys(measured).length} endpoints, profile=${next.environment.profile})`,
        );
      }
      return 0;
    }

    const failures = [];
    const rows = {};
    for (const [name, m] of Object.entries(measured)) {
      const base = baseline.endpoints?.[name];
      if (!base) {
        failures.push(`${name}: measured but missing from baseline (run --update-baseline)`);
        rows[name] = { ...m, baselineP95Ms: null, thresholdMs: null, ok: false };
        continue;
      }
      const threshold =
        Math.max(
          base.p95Ms * tolerance.p95Multiplier,
          base.p95Ms + tolerance.p95FloorMs,
        ) * opts.toleranceScale;
      const okP95 = m.p95Ms <= threshold;
      const okErr = m.errorRate <= tolerance.maxErrorRate;
      const wireThreshold =
        typeof base.wireBytes === "number"
          ? Math.max(base.wireBytes * 4, base.wireBytes + 65536)
          : null;
      const okWire = wireThreshold !== null && m.wireBytes <= wireThreshold;
      if (wireThreshold === null)
        failures.push(
          `${name}: baseline entry has no wireBytes (pre-round-54 baseline; run --update-baseline)`,
        );
      else if (!okWire)
        failures.push(
          `${name}: wire bytes ${m.wireBytes} (${m.contentEncoding}) exceeds ` +
            `threshold ${wireThreshold} (baseline ${base.wireBytes} ` +
            `${base.contentEncoding || "identity"}; lost gzip variant?)`,
        );
      if (!okP95)
        failures.push(
          `${name}: p95 ${m.p95Ms}ms exceeds threshold ${round2(threshold)}ms ` +
            `(baseline p95 ${base.p95Ms}ms, multiplier ${tolerance.p95Multiplier}x, ` +
            `floor +${tolerance.p95FloorMs}ms, scale ${opts.toleranceScale})`,
        );
      if (!okErr)
        failures.push(
          `${name}: error rate ${m.errorRate} exceeds max ${tolerance.maxErrorRate} ` +
            `(${m.errors}/${m.samples} non-200)`,
        );
      rows[name] = {
        ...m,
        baselineP95Ms: base.p95Ms,
        thresholdMs: round2(threshold),
        baselineWireBytes: base.wireBytes ?? null,
        wireThresholdBytes: wireThreshold,
        ok: okP95 && okErr && okWire,
      };
    }
    for (const name of Object.keys(baseline.endpoints || {})) {
      if (!(name in measured))
        failures.push(`${name}: in baseline but not measured (stale baseline entry)`);
    }

    if (opts.json) {
      console.log(
        JSON.stringify(
          {
            ok: failures.length === 0,
            baseUrl: BASE,
            profile: opts.baseUrl ? "external" : profile,
            tolerance: { ...tolerance, toleranceScale: opts.toleranceScale },
            endpoints: rows,
            failures,
          },
          null,
          2,
        ),
      );
    } else {
      printTable(rows, baseline);
      if (failures.length) {
        console.error(`\nperf-guard FAIL (${failures.length}):`);
        for (const f of failures) console.error(`  ${f}`);
      } else {
        console.log(
          `\nperf-guard OK: all ${Object.keys(rows).length} endpoints within ` +
            `p95 tolerance (profile=${opts.baseUrl ? "external" : profile}, ` +
            `scale=${opts.toleranceScale})`,
        );
      }
    }
    return failures.length ? 1 : 0;
  } finally {
    if (server) {
      server.kill("SIGTERM");
      await Promise.race([
        new Promise((r) => server.once("exit", r)),
        sleep(3000),
      ]);
      if (server.exitCode === null) server.kill("SIGKILL");
    }
    mock.server.close();
    measureAgent.destroy();
    if (dataRoot) fs.rmSync(dataRoot, { recursive: true, force: true });
  }
}

function printTable(rows, baseline) {
  const nameW = Math.max(...Object.keys(rows).map((n) => n.length));
  const pad = (s, w) => String(s).padStart(w);
  console.log(
    `${"endpoint".padEnd(nameW)}  ${pad("n", 4)} ${pad("err%", 5)} ` +
      `${pad("p50ms", 8)} ${pad("p95ms", 8)} ${pad("p99ms", 8)} ${pad("wireB", 8)}` +
      (baseline ? ` ${pad("baseP95", 8)} ${pad("thresh", 8)}  verdict` : ""),
  );
  for (const [name, m] of Object.entries(rows)) {
    let line =
      `${name.padEnd(nameW)}  ${pad(m.samples, 4)} ` +
      `${pad((m.errorRate * 100).toFixed(1), 5)} ${pad(m.p50Ms.toFixed(2), 8)} ` +
      `${pad(m.p95Ms.toFixed(2), 8)} ${pad(m.p99Ms.toFixed(2), 8)} ${pad(m.wireBytes, 8)}`;
    if (baseline) {
      line +=
        ` ${pad(m.baselineP95Ms?.toFixed(2) ?? "-", 8)} ` +
        `${pad(m.thresholdMs?.toFixed(2) ?? "-", 8)}  ${m.ok ? "ok" : "FAIL"}`;
    }
    console.log(line);
  }
}

main()
  .then((code) => {
    process.exitCode = code;
  })
  .catch((e) => {
    console.error(`perf-guard: setup failure: ${e.message}`);
    process.exitCode = 2;
  });
