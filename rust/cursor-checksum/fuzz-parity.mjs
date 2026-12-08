// Fuzz parity: random args vs original cursorChecksum.js.
// Run: node fuzz-parity.mjs [iterations]
import { createRequire } from 'node:module';
import { inspect } from 'node:util';
const require = createRequire(import.meta.url);

const FIXED = 1760000000123;
const RealDate = Date;
globalThis.Date = new Proxy(RealDate, {
  get(t, p, r) { if (p === 'now') return () => FIXED; return Reflect.get(t, p, r); },
  construct(t, args) { return args.length ? new RealDate(...args) : new RealDate(FIXED); },
});

const orig = await import('../../js/9router/open-sse/utils/.cursorChecksum.orig.js');
const rust = await import('../../js/9router/open-sse/utils/cursorChecksum.js');

const N = parseInt(process.argv[2] || '5000', 10);
let seed = 0x9e3779b9;
function rnd() { seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; seed >>>= 0; return seed / 4294967296; }
function pick(a) { return a[Math.floor(rnd() * a.length)]; }

const STR_POOL = [
  '', 'a', 'abc', 'hello', '::x::y', ' ', '  ', '\t\n', 'null', 'undefined',
  'true', 'false', 'NaN', 'Infinity', '-Infinity', '0x1F', '1e3', '.5', '5.',
  '1,000', 'héllo', '', 'a\u{1F600}z', 'x\uD800y', '\uDC00', '\uD800\uD800',
  'very long '.repeat(20), 'salt', 'machineId', 'Bearer tok',
];
const NUM_POOL = [0, 1, -1, 2, 100, 1.5, -0.5, NaN, Infinity, -Infinity, -0, 255, 256, 1e10, 1e21, -1e21, 9007199254740991];
const BOOL_POOL = [true, false];
const NIL_POOL = [null, undefined];

function randString() {
  if (rnd() < 0.6) return pick(STR_POOL);
  const len = Math.floor(rnd() * 12);
  let s = '';
  for (let i = 0; i < len; i++) {
    const r = rnd();
    if (r < 0.7) s += String.fromCharCode(32 + Math.floor(rnd() * 95));
    else if (r < 0.85) s += String.fromCharCode(Math.floor(rnd() * 0x800));
    else if (r < 0.95) s += String.fromCharCode(0xD800 + Math.floor(rnd() * 0x800)); // surrogates
    else s += String.fromCodePoint(0x10000 + Math.floor(rnd() * 0x1000));
  }
  return s;
}

function randValue(depth) {
  const r = rnd();
  if (depth > 2 || r < 0.45) {
    const p = rnd();
    if (p < 0.4) return randString();
    if (p < 0.7) return pick(NUM_POOL);
    if (p < 0.8) return pick(BOOL_POOL);
    if (p < 0.9) return pick(NIL_POOL);
    if (p < 0.95) return BigInt(Math.floor(rnd() * 2000) - 1000);
    return randString();
  }
  if (r < 0.75) {
    const n = Math.floor(rnd() * 5);
    return Array.from({ length: n }, () => randValue(depth + 1));
  }
  const o = {};
  const n = Math.floor(rnd() * 4);
  for (let i = 0; i < n; i++) o[pick(['a', 'b', 'length', '0', '1', 'x']) + i] = randValue(depth + 1);
  if (rnd() < 0.3) o.length = pick([0, 1, 2, 3, '2', -1, 1.5]);
  return o;
}

function randBytes() {
  const n = Math.floor(rnd() * 8);
  const a = Array.from({ length: n }, () => Math.floor(rnd() * 256));
  return rnd() < 0.5 ? new Uint8Array(a) : Buffer.from(a);
}

function outcome(fn, ...args) {
  try { return { v: fn(...args) }; } catch (e) { return { e }; }
}
function show(x) {
  if (x.e) {
    const msg = x.e.message.replace(/[\uD800-\uDFFF]/g, '�');
    return `THROW:${x.e.constructor.name}:${msg}`;
  }
  return JSON.stringify(x.v, (k, v) => typeof v === 'bigint' ? `bigint:${v}` : v === undefined ? '__undef__' : v);
}

let pass = 0, fail = 0;
const fails = [];
function check(method, args) {
  const a = outcome(m => m[method](...args), orig);
  const b = outcome(m => m[method](...args), rust);
  if (show(a) === show(b)) { pass++; return; }
  fail++;
  if (fails.length < 40) fails.push({ method, args: inspect(args, { depth: 4 }).slice(0, 200), sa: show(a).slice(0, 250), sb: show(b).slice(0, 250) });
}

for (let i = 0; i < N; i++) {
  const a = randValue(0);
  const b = randValue(0);
  const c = rnd() < 0.15 ? randBytes() : randValue(0);
  check('generateHashed64Hex', [a]);
  check('generateHashed64Hex', [a, b]);
  check('generateSessionId', [a]);
  check('generateSessionId', [c]);
  check('generateCursorChecksum', [a]);
  check('generateCursorChecksum', [c]);
}

console.log(`${pass}/${pass + fail} fuzz parity`);
for (const f of fails) {
  console.log('\nFAIL', f.method, f.args);
  console.log('  orig:', f.sa);
  console.log('  rust:', f.sb);
}
process.exit(fail ? 1 : 0);
