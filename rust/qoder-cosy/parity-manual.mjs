// Manual parity harness: deterministic oracle.mjs vs the Rust index.cjs.
// Both sides take the same trailing `entropy` arg ({uuids, now, rsaBytes})
// so every nondeterminism source is pinned identically.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const rust = require('./index.cjs');
const oracle = await import('./oracle.mjs');

let pass = 0, fail = 0;
const fails = [];

function outcome(mod, fn, args) {
  try { return { ok: true, value: mod[fn](...args) }; }
  catch (e) { return { ok: false, error: e?.constructor?.name + ': ' + (e?.message ?? String(e)), stack: e?.stack?.split('\n').slice(1, 8).join(' | ') }; }
}
const norm = (v) => {
  if (v instanceof Date) return { $d: Number.isNaN(v.getTime()) ? 'Invalid' : v.getTime() };
  if (Array.isArray(v)) return v.map(norm);
  if (v instanceof Map) return new Map([...v].map(([k, x]) => [norm(k), norm(x)]));
  if (v instanceof Set) return new Set([...v].map(norm));
  if (v instanceof Uint8Array) return { $u8: Array.from(v) };
  if (Buffer.isBuffer(v)) return { $buf: Array.from(v) };
  if (v && typeof v === 'object' && Object.getPrototypeOf(v) === Object.prototype)
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, norm(x)]));
  return v;
};
function eq(a, b) {
  try { assert.deepStrictEqual(norm(a), norm(b)); return true; } catch { return false; }
}
// Wire-level divergences the JSON codec cannot express — documented in
// docs/behavioral-spec/04-core-engine/qoder-cosy.md.
const badArg = (a) =>
  a instanceof ArrayBuffer || a instanceof DataView || a instanceof Date ||
  (a && typeof a === 'object' && Object.values(a).some((x) => typeof x === 'function'));
function check(tag, fn, args) {
  if (args.some(badArg)) return;
  const got = outcome(rust, fn, args);
  const want = outcome(oracle, fn, args);
  const strip = (o) => (o.ok ? { ok: true, value: o.value } : { ok: false, error: o.error });
  if (eq(strip(got), strip(want))) { pass++; return; }
  fail++;
  if (fails.length < 30)
    fails.push({ tag, fn, args: JSON.stringify(args).slice(0, 300), got, want });
}

// marker revival (same codec as gen-inputs.mjs / index.cjs)
const revive = (v) => Array.isArray(v) ? v.map(revive)
  : v && typeof v === 'object'
    ? (v.$undefined !== undefined ? undefined
      : v.$utf16 ? String.fromCharCode(...v.$utf16)
      : v.$num !== undefined ? Number(v.$num)
      : v.$bigint !== undefined ? BigInt(v.$bigint)
      : v.$date !== undefined ? new Date(v.$date)
      : v.$map ? new Map(v.$map.map(([k, x]) => [revive(k), revive(x)]))
      : v.$set ? new Set(v.$set.map(revive))
      : v.$bytes ? new Uint8Array(v.$bytes)
      : v.$buffer ? Buffer.from(v.$buffer)
      : Object.fromEntries(Object.entries(v).map(([k, x]) => [k, revive(x)])))
    : v;

// entropy fixtures (rsaBytes must stay nonzero: the rsa crate resamples
// zero padding bytes, the oracle uses them verbatim — see the spec).
const rsaBytes = (seed = 11) =>
  Array.from({ length: 140 }, (_, i) => ((i * 37 + seed) % 255) + 1);
const ent = (over = {}) => ({
  uuids: [
    '11111111-2222-4333-8444-555555555555',
    'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee',
    '01234567-89ab-4def-8abc-def012345678',
    'fedcba98-7654-4cba-8fed-cba987654321',
  ],
  now: 1735689600000,
  rsaBytes: rsaBytes(),
  ...over,
});

// 1) replay recorded curated inputs verbatim
const inputs = readFileSync(new URL('./inputs.jsonl', import.meta.url), 'utf8')
  .trim().split('\n').map((l) => JSON.parse(l));
for (const c of inputs) check('inputs', c.fn, c.args.map(revive));

// 2) exotic scalar/object args per function
const weird = [
  undefined, null, 0, -0, NaN, Infinity, -Infinity, '', ' ', 'x',
  true, false, 5, 1.5, -7, 10n, 0n, -5n, [], [1, 2], [null], {}, { a: 1 },
  { length: 2, 0: 65, 1: 66 }, { length: '2', 0: 65 }, { length: undefined },
  { length: null }, { length: 2.9 }, { length: -1 }, { length: Infinity },
  { toString: 1 }, { valueOf: 5 }, { toString: null },
  { valueOf: 0 }, { valueOf: false }, { valueOf: '' }, { valueOf: null },
  { valueOf: undefined }, { valueOf: {} }, { valueOf: [] }, { valueOf: 'x' },
  { valueOf: 5, length: 2, 0: 65, 1: 66 }, { valueOf: 0, length: 2, 0: 65, 1: 66 },
  { type: 'Buffer', data: [72, 105] }, { type: 'Buffer', data: 'str' },
  { type: 'buffer', data: [72] }, { type: 'Buffer' },
  { length: undefined, type: 'Buffer', data: [72, 105] },
  new Map([['a', 1]]), new Set([1, 2]),
  new Uint8Array([72, 105]), new Uint8Array(0),
  Buffer.from('hi'), Buffer.alloc(0), Buffer.from([0, 255, 128]),
  'lone\uD800surrogate', '\uD800', 'a\uDFFFb', 'ÿ',
];
for (const w of weird) {
  // uuid strings must be well-formed: a lone surrogate cannot cross the
  // JSON wire into a Rust String (documented wire limitation).
  check('weird-gen', 'generateMachineId', [ent({ uuids: ['u-1'] })]);
  check('weird-derive', 'deriveMachineId', w ? [w] : [w, ent()]);
  check('weird-derive-ent', 'deriveMachineId', [w, ent()]);
  check('weird-body', 'buildCosyHeaders', [
    w, 'https://api.example.com/algo/v2/chat',
    { userId: 'u', authToken: 't' }, ent()]);
  check('weird-url', 'buildCosyHeaders', [
    'b', w, { userId: 'u', authToken: 't' }, ent()]);
  check('weird-creds', 'buildCosyHeaders', [
    'b', 'https://h/p', w, ent()]);
}

// 3) creds matrix: userId/authToken/name/email/machineId shapes
const creds = [
  {}, { userId: 'u', authToken: 't' },
  { userId: 'u', authToken: 't', name: 'n', email: 'e' },
  { userId: 'u', authToken: 't', name: '', email: 0 },
  { userId: 'u', authToken: 't', machineId: 'fixed-mid' },
  { userId: 'u', authToken: 't', machineId: 0 },
  { userId: 'u', authToken: 't', machineId: {} },
  { userId: 'u', authToken: 't', machineId: [] },
  { userId: 'u', authToken: 't', machineId: Buffer.from('mid') },
  { userId: 'u', authToken: 't', machineId: 10n },
  { userId: 'u', authToken: 't', machineId: NaN },
  { userId: 'u', authToken: 't', machineId: 'lone\uD800' },
  { userId: 0, authToken: 't' }, { userId: false, authToken: 't' },
  { userId: NaN, authToken: 't' }, { userId: [], authToken: 't' },
  { userId: {}, authToken: 't' }, { userId: 'u', authToken: 0 },
  { userId: 'u', authToken: false }, { userId: 'u', authToken: NaN },
  { userId: 'u', authToken: {} }, { userId: 'u', authToken: [] },
  { userId: 'u', authToken: 't', name: { nested: [1, 'x'] }, email: { a: 1 } },
  { userId: 'u', authToken: 't', name: Buffer.from('nm'), email: new Uint8Array([65]) },
  { userId: 'u', authToken: 't', name: 10n, email: -0 },
  { userId: 'u', authToken: 't', name: 'lone\uD800', email: 'a\uDFFFb' },
  { userId: 'u', authToken: 't', constructor: { name: 'X' } },
  null, undefined, 'str', 5, true, [], [1], 10n,
];
for (const c of creds) {
  check('creds', 'buildCosyHeaders', ['b', 'https://h/p', c, ent()]);
}

// 4) body shapes through the Buffer.from paths
const bodies = [
  Buffer.from('hi'), Buffer.alloc(0), Buffer.from([0, 255, 128, 1]),
  'latin1ÿ', '', 'x'.repeat(1000),
  new Uint8Array([1, 2, 250]), new Uint8Array(0),
  [1, 2, 300, -1, 'x', null, undefined, true, {}, []],
  { length: 4, 0: 65, 1: 'B', 2: 0x1ff, 3: -3 },
  { length: '3' }, { length: 2.9, 0: 65, 1: 66 },
  { type: 'Buffer', data: [72, 105] }, { type: 'Buffer' },
  null, undefined, 0, false, 3.7, NaN, Infinity, {},
  { valueOf: 5 }, { valueOf: 0, length: 2, 0: 65, 1: 66 },
];
for (const b of bodies) {
  check('body', 'buildCosyHeaders', [
    b, 'https://api.example.com/algo/v2/chat',
    { userId: 'u', authToken: 't' }, ent({ rsaBytes: rsaBytes(23) })]);
}

// 5) URL shapes for computeSigPath
const urls = [
  'https://api.example.com/algo/v2/chat',
  'https://api.example.com/v1/models?x=1#f',
  'http://h/algo', 'http://h/algofoo', 'http://h/ALGO/x',
  'http://h/algo/', 'https://h/a%20b/c', 'ftp://h/p',
  'not a url', '', ' ', '12345', 'http://[::1]/p',
  null, undefined, 0, {}, [], true,
];
for (const u of urls) {
  check('url', 'buildCosyHeaders', ['b', u, { userId: 'u', authToken: 't' }, ent()]);
}

// 6) entropy edge shapes (uuids/now/rsaBytes variants)
for (const e of [
  ent({ uuids: ['short'] }),
  ent({ uuids: ['x'.repeat(100)] }),
  ent({ uuids: [], now: 0, rsaBytes: [] }),       // empty pools -> OS entropy: skip
  ent({ now: -1 }), ent({ now: 0.5 }), ent({ now: 1e15 }),
  ent({ rsaBytes: rsaBytes(1).concat(rsaBytes(2)) }),
]) {
  // skip cases that would fall back to OS entropy (nondeterministic)
  const hasUuids = Array.isArray(e.uuids) && e.uuids.length >= 4;
  const hasRsa = Array.isArray(e.rsaBytes) && e.rsaBytes.length >= 109;
  if (!hasUuids || !hasRsa) continue;
  // oracle.mjs shift()s ent.uuids — hand each call a fresh copy.
  const fresh = () => ({ ...e, uuids: [...e.uuids], rsaBytes: [...e.rsaBytes] });
  check('entropy', 'buildCosyHeaders', ['b', 'https://h/p', { userId: 'u', authToken: 't' }, fresh()]);
  check('entropy-gen', 'generateMachineId', [fresh()]);
  check('entropy-derive', 'deriveMachineId', [0, fresh()]);
}

console.log(`parity: ${pass} pass / ${fail} fail`);
for (const f of fails) console.log(JSON.stringify(f));
process.exit(fail ? 1 : 0);
