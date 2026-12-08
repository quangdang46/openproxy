// Fuzz parity: random inputs across all 22 ported exports.
// Run from rust/cursor-protobuf/: node fuzz-parity.mjs [iterations]
import { inspect } from 'node:util';

const orig = await import('../../js/9router/open-sse/utils/.cursorProtobuf.orig.js');
const rust = await import('../../js/9router/open-sse/utils/cursorProtobuf.js');

function deepEq(a, b) {
  if (Object.is(a, b)) return true;
  if (typeof a === 'number' && typeof b === 'number' && Number.isNaN(a) && Number.isNaN(b)) return true;
  if (a instanceof Map || b instanceof Map) {
    if (!(a instanceof Map && b instanceof Map) || a.size !== b.size) return false;
    const ea = [...a.entries()], eb = [...b.entries()];
    return ea.every(([k, v], i) => deepEq(k, eb[i][0]) && deepEq(v, eb[i][1]));
  }
  if (Array.isArray(a) || Array.isArray(b)) {
    return Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((x, i) => deepEq(x, b[i]));
  }
  const aView = ArrayBuffer.isView(a), bView = ArrayBuffer.isView(b);
  if (aView || bView) {
    if (!(aView && bView) || a.length !== b.length) return false;
    return [...a].every((x, i) => x === b[i]);
  }
  if (a instanceof Date || b instanceof Date) {
    return a instanceof Date && b instanceof Date && a.getTime() === b.getTime();
  }
  if (a && b && typeof a === 'object' && typeof b === 'object') {
    const ka = Object.keys(a), kb = Object.keys(b);
    return ka.length === kb.length && ka.every(k => Object.prototype.hasOwnProperty.call(b, k) && deepEq(a[k], b[k]));
  }
  return false;
}

const N = Number(process.argv[2] || 20000);
let seed = 0x9e3779b9;
function rnd() { seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; seed >>>= 0; return seed / 4294967296; }
function pick(a) { return a[Math.floor(rnd() * a.length)]; }
function ri(n) { return Math.floor(rnd() * n); }

const SCALARS = [null, undefined, true, false, 0, 1, -1, 0.5, -2.5, 127, 128, 300, 1e10, NaN, Infinity, -Infinity,
  '', 'a', 'hello', 'mcp_custom_Read', 'mcp__srv__tool', 'x\nmc_model', '\u00e9', '5', 5n, [], [1], [1, 2], {}, { a: 1 }];

function randValue(depth) {
  if (depth <= 0 || rnd() < 0.45) return pick(SCALARS);
  if (rnd() < 0.5) return Array.from({ length: ri(4) }, () => randValue(depth - 1));
  const o = {};
  for (let i = 0, n = ri(4); i < n; i++) o[pick(['a', 'b', 'k', 'x y', '0', '1', '10', 'fn', 'name', 'tool_name'])] = randValue(depth - 1);
  return o;
}
function randBytes() {
  const kind = ri(4);
  if (kind === 0) return new Uint8Array(Array.from({ length: ri(40) }, () => ri(256)));
  if (kind === 1) return Buffer.from(Array.from({ length: ri(40) }, () => ri(256)));
  if (kind === 2) return Array.from({ length: ri(40) }, () => ri(256));
  // semi-valid protobuf-ish: small field tags + varints
  const out = [];
  for (let i = 0, n = ri(12); i < n; i++) out.push(pick([0x08, 0x0a, 0x10, 0x12, 0x1a, 0x22, 0x2a, 0x32, 0x0b, 0x0d, 0x0f, ri(256)]));
  return new Uint8Array(out);
}
function randToolResult() {
  const o = {};
  if (rnd() < 0.8) o.tool_name = pick(['Write', 'Read', 'mcp__srv__tool', 'mcp_custom_X', 'mcp_a_b', '', 'plain', 5, null]);
  if (rnd() < 0.8) o.tool_call_id = pick(['c1', 'id\nmc_m', 'x\nmc_', 'only', '', 'a\nb\nc']);
  if (rnd() < 0.5) o.raw_args = pick(['{}', '{"a":1}', '', 'raw']);
  if (rnd() < 0.5) o.result_content = pick(['done', '', 'res', 5]);
  if (rnd() < 0.4) o.result = pick(['r', '']);
  if (rnd() < 0.4) o.tool_index = pick([0, 1, 2, -1, 'x']);
  if (rnd() < 0.3) o.index = pick([1, 3]);
  if (rnd() < 0.1) return pick([null, 5, 'str', {}]);
  return o;
}
function randTool() {
  const o = {};
  if (rnd() < 0.7) o.function = rnd() < 0.8 ? { name: pick(['fn', 'f2', '']), description: pick(['d', '']), parameters: randValue(1) } : pick([null, 5]);
  if (rnd() < 0.7) o.name = pick(['top', 'nm', '']);
  if (rnd() < 0.5) o.description = pick(['td', '']);
  if (rnd() < 0.4) o.parameters = randValue(1);
  if (rnd() < 0.4) o.input_schema = randValue(1);
  if (rnd() < 0.3) o.inputSchema = randValue(1);
  return o;
}

// ---- decode-input corpus ----
// orig decodeMessage non-terminates when a LEN length varint decodes negative
// (int32 wrap) making pos regress — faithfully reproduced in Rust, untestable.
// Decode fuzz therefore uses encoder outputs + truncations/mutations, guarded
// by a flat pos-monotonicity walk for the non-recursive decoders.
function u8(x) { return x instanceof Uint8Array ? x : Uint8Array.from(x || []); }
function callOrig(name, ...args) {
  try { const v = orig[name](...args); return v == null ? null : u8(v); } catch { return null; }
}
const encoders = [
  () => callOrig('encodeVarint', pick(SCALARS.concat([ri(1e6), ri(2 ** 40)]))),
  () => callOrig('encodeField', ri(20), pick([0, 1, 2, 5]), randValue(1)),
  () => callOrig('encodeMessage', pick(['hi', '', 5, null]), pick(['user', 'assistant']), 'mid', null, !!rnd(), !!rnd(), [randToolResult()], null),
  () => callOrig('encodeAgentValue', randValue(3)),
  () => callOrig('encodeMcpTools', [randTool(), randTool()]),
  () => callOrig('buildToolResultRequest', randToolResult()),
  () => callOrig('encodeInstruction', randValue(1)),
  () => callOrig('encodeModel', pick(['gpt-5', 'x', 5, null])),
  () => callOrig('encodeMcpResultSuccess', { textItems: ['a'], imageItems: [], isError: !!rnd() }),
];
function corpusBuf() {
  const b = pick(encoders)();
  if (!b || b.length === 0) return new Uint8Array([ri(256)]);
  const kind = ri(4);
  if (kind === 0) return b;
  if (kind === 1) return b.subarray(0, ri(b.length + 1));
  if (kind === 2) { const c = b.slice(); c[ri(c.length)] ^= 1 << ri(8); return c; }
  const c = b.slice(); c[ri(c.length)] = ri(256); return c;
}
// flat decodeMessage walk — false if pos can regress (non-termination risk)
function terminates(data) {
  const n = data.length;
  let pos = 0, guard = 0;
  const rdVarint = p => {
    let r = 0, s = 0;
    while (p < n) { const b = data[p]; r |= (b & 0x7F) << s; p++; if (!(b & 0x80)) break; s += 7; }
    return [r, p];
  };
  while (pos < n) {
    if (++guard > n + 8) return false;
    const [tag, p1] = rdVarint(pos);
    const wt = tag & 7;
    let np;
    if (wt === 0) { const [, p2] = rdVarint(p1); np = p2; }
    else if (wt === 2) { const [len, p2] = rdVarint(p1); np = p2 + len; }
    else if (wt === 1) np = p1 + 8;
    else if (wt === 5) np = p1 + 4;
    else np = p1;
    if (np <= pos) return false;
    pos = np;
  }
  return true;
}
function safeCorpus() {
  for (let t = 0; t < 20; t++) {
    const b = corpusBuf();
    if (terminates(b)) return b;
  }
  return new Uint8Array([0]);
}
// whole-or-truncated encoder output only — prefix of a valid encoding is
// always prefix-valid, so recursive decoders provably terminate.
function truncCorpus() {
  for (let t = 0; t < 20; t++) {
    const b = corpusBuf();
    if (b.length > 1 && ri(2) === 0) return b.subarray(0, ri(b.length));
    return b;
  }
}
// per-decoder corpora: recursive decoders only see same-schema encoder output
const agentCorpus = () => { const v = randValue(3); const b = callOrig('encodeAgentValue', v); return b && b.length ? (ri(3) === 0 ? b.subarray(0, ri(b.length)) : b) : new Uint8Array([ri(256)]); };
const mcpArgsCorpus = () => { const b = callOrig('encodeMcpTools', [randTool(), randTool()]); return b && b.length ? (ri(3) === 0 ? b.subarray(0, ri(b.length)) : b) : new Uint8Array([ri(256)]); };
const extractCorpus = () => {
  const b = pick([
    () => callOrig('encodeMessage', pick(['hi', 'hello world', '']), pick(['user', 'assistant']), 'mid', null, !!rnd(), !!rnd(), [randToolResult()], null),
    () => callOrig('buildToolResultRequest', randToolResult()),
    () => callOrig('encodeMcpResultSuccess', { textItems: ['a', 'b'], imageItems: [], isError: !!rnd() }),
    () => callOrig('encodeAgentValue', randValue(2)),
  ])();
  if (!b || !b.length) return new Uint8Array([ri(256)]);
  return ri(3) === 0 ? b.subarray(0, ri(b.length)) : b;
};

let pass = 0, fail = 0;
const fails = [];
function outcome(fn, ...args) {
  try { return { v: fn(...args) }; } catch (e) { return { e }; }
}
let ci = 0;
function check(name, args) {
  if (process.env.TRACE) console.error(`check ${ci} ${name} ${inspect(args, { depth: 4, maxStringLength: 80, maxArrayLength: 20 })} heap=${(process.memoryUsage().heapUsed / 1048576) | 0}MB`);
  const a = outcome((...x) => orig[name](...x), ...args);
  const b = outcome((...x) => rust[name](...x), ...args);
  ci++;
  const norm = m => m.replace(/[\uD800-\uDFFF]/g, '�');
  const same = (a.e || b.e)
    ? (a.e && b.e && a.e.constructor === b.e.constructor && norm(a.e.message) === norm(b.e.message))
    : deepEq(a.v, b.v);
  if (same) pass++;
  else {
    fail++;
    if (fails.length < 25) fails.push({ name, args: inspect(args, { depth: 5 }), a: a.e ? `THROW:${a.e.message}` : inspect(a.v, { depth: 5 }), b: b.e ? `THROW:${b.e.message}` : inspect(b.v, { depth: 5 }) });
  }
}

for (let i = 0; i < N; i++) {
  if (i % 50 === 0) console.error(`iter ${i} heap=${(process.memoryUsage().heapUsed / 1048576) | 0}MB`);
  check('encodeVarint', [pick(SCALARS.concat([ri(1e6), ri(2 ** 40)]))]);
  check('encodeField', [pick([ri(20), -1, 1.5]), pick([0, 1, 2, 5, 3, '0', '2', null]), randValue(1)]);
  check('decodeVarint', [safeCorpus(), pick([0, 1, 2, 5, -1, 1.5, 'x', NaN])]);
  check('decodeField', [safeCorpus(), pick([0, 1, 2, 5, -1, 1.5])]);
  check('decodeMessage', [safeCorpus()]);
  check('encodeMessage', [pick(['hi', '', 5, null]), ri(4), pick(['id', '', 5]), null, !!rnd(), !!rnd(), rnd() < 0.5 ? [randToolResult()] : randValue(1), rnd() < 0.3 ? 'b' : null]);
  check('encodeInstruction', [randValue(1)]);
  check('encodeModel', [randValue(1)]);
  check('encodeMessageId', [randValue(1), ri(4), rnd() < 0.5 ? randValue(1) : null]);
  check('encodeMcpTool', [rnd() < 0.8 ? randTool() : randValue(1)]);
  check('encodeToolResult', [randToolResult()]);
  check('buildToolResultRequest', [randToolResult()]);
  check('extractTextFromResponse', [extractCorpus()]);
  check('encodeAgentValue', [randValue(3)]);
  check('encodeMcpToolDefinition', [rnd() < 0.8 ? randTool() : randValue(1)]);
  check('encodeMcpTools', [rnd() < 0.7 ? Array.from({ length: ri(3) }, randTool) : pick([null, {}, 'ab', 5, [null]])]);
  check('encodeMcpResultSuccess', [rnd() < 0.8 ? { textItems: Array.from({ length: ri(3) }, () => pick(['a', '', 5, null])), imageItems: Array.from({ length: ri(2) }, () => pick([{ data: randBytes(), mimeType: 'image/png' }, 's', null])), isError: !!rnd() } : pick([null, 5, {}, { textItems: 'x' }, { imageItems: null }])]);
  check('encodeMcpResultError', [randValue(1)]);
  check('encodeMcpResultToolNotFound', [randValue(1)]);
  // decodeAgentValue on orig-produced bytes for coverage
  check('decodeAgentValue', [agentCorpus()]);
  check('decodeMcpArgs', [mcpArgsCorpus()]);
}

console.log(`${pass} pass, ${fail} fail`);
for (const f of fails) {
  console.log('---', f.name, f.args);
  console.log('  orig:', f.a);
  console.log('  rust:', f.b);
}
process.exit(fail ? 1 : 0);
