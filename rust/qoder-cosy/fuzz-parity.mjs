// Fuzz parity: random JS values through oracle.mjs and the Rust index.cjs.
// Every call that can consume entropy gets a fresh pinned `entropy` arg
// ({uuids, now, rsaBytes}) so both sides see identical randomness.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const rust = require('./index.cjs');
const oracle = await import('./oracle.mjs');

let seed = 0x9e3779b9;
const rand = () => (seed = (seed * 1664525 + 1013904223) >>> 0) / 4294967296;
const ri = (n) => Math.floor(rand() * n);
const pick = (a) => a[ri(a.length)];

function outcome(mod, fn, args) {
  try { return { ok: true, value: mod[fn](...args) }; }
  catch (e) { return { ok: false, error: e?.constructor?.name + ': ' + (e?.message ?? String(e)) }; }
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

// rsaBytes must be nonzero: the rsa crate resamples zero PS bytes while the
// oracle uses them verbatim (documented in the spec).
const rsaBytes = () =>
  Array.from({ length: 140 }, (_, i) => ((i * 37 + ri(200) + 1) % 255) + 1);
const uuid = () =>
  'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g,
    (c) => ((c === 'x' ? ri(16) : (ri(4) | 8))).toString(16));
const ent = () => ({
  uuids: Array.from({ length: 6 }, uuid),
  now: pick([0, 1, 946684800000, 1735689600000, -1, 1e12, ri(2 ** 40)]),
  rsaBytes: rsaBytes(),
});

const scalarPool = [undefined, null, true, false, 0, -0, 1, -1, 0.5, -2.5, NaN,
  Infinity, -Infinity, '', ' ', 'x', 'ÿ', 'lone\uD800', '\uD800x', 'a\uDFFFb',
  [], [1, 'a'], {}, { a: 1 }, { length: 2, 0: 65, 1: 66 }, { length: 'x' },
  { length: Infinity }, { length: -1 }, { length: 2.9, 0: 65, 1: 66 },
  { length: null }, { valueOf: 5 }, { toString: 1 }, { toString: null },
  { valueOf: 0 }, { type: 'Buffer', data: [72, 105] }, { type: 'Buffer' },
  10n, 0n, -3n, new Map([['k', 1]]), new Set([1, 2]),
  new Uint8Array([72, 105]), new Uint8Array(0),
  Buffer.from('hi'), Buffer.alloc(0), Buffer.from([0, 255, 128]),
  'https://api.example.com/algo/v2/chat', 'http://h/algofoo', 'not a url',
  'user-1', 'dt-token-abc'];
const credsKeys = ['userId', 'authToken', 'name', 'email', 'machineId',
  'organizationId', 'extra'];

function randValue(depth) {
  const r = rand();
  if (depth > 2 || r < 0.55) return pick(scalarPool);
  if (r < 0.75) {
    const n = ri(4);
    return Array.from({ length: n }, () => randValue(depth + 1));
  }
  const n = ri(4);
  const o = {};
  for (let i = 0; i < n; i++) o[pick(credsKeys)] = randValue(depth + 1);
  return o;
}

const fns = ['generateMachineId', 'deriveMachineId', 'buildCosyHeaders'];

const dumpArgs = (args) => JSON.stringify(args, (k, v) =>
  typeof v === 'bigint' ? v.toString() + 'n' : v)?.slice(0, 300);
// Wire-unrepresentable values anywhere in the arg tree: ArrayBuffer/DataView
// encode as `{}`; a revived Date's Date#toString is locale-bound; callable
// toString/valueOf can't cross.
const badArg = (a) => {
  if (a instanceof ArrayBuffer || a instanceof DataView) return true;
  if (a instanceof Date) return !Number.isNaN(a.getTime());
  if (Array.isArray(a)) return a.some(badArg);
  if (a instanceof Map) return [...a.keys()].some(badArg) || [...a.values()].some(badArg);
  if (a instanceof Set) return [...a].some(badArg);
  if (a && typeof a === 'object' && !(a instanceof Uint8Array) && !Buffer.isBuffer(a))
    return Object.values(a).some(badArg) || Object.values(a).some((x) => typeof x === 'function');
  return typeof a === 'function';
};

let pass = 0, fail = 0, skip = 0;
const fails = [];
const N = 20000;
for (let i = 0; i < N; i++) {
  const fn = pick(fns);
  let args;
  if (fn === 'generateMachineId') {
    args = [ent()];
  } else if (fn === 'deriveMachineId') {
    const seed = randValue(0);
    // falsy seeds consume a uuid; truthy ones are deterministic either way
    args = seed ? [seed] : [seed, ent()];
  } else {
    args = [randValue(0), randValue(0), randValue(0), ent()];
  }
  // entropy objects are always wire-clean; badArg on them is a no-op.
  if (args.some(badArg)) { skip++; continue; }
  const got = outcome(rust, fn, args);
  const w = outcome(oracle, fn, args);
  const strip = (o) => (o.ok ? { ok: true, value: o.value } : { ok: false, error: o.error });
  if (eq(strip(got), strip(w))) { pass++; continue; }
  fail++;
  if (fails.length < 20) fails.push({ fn, args: dumpArgs(args), got, want: w });
}

console.log(`fuzz-parity: ${pass} pass, ${fail} fail, ${skip} skipped`);
for (const f of fails) console.log(JSON.stringify(f, null, 1)?.slice(0, 1500));
process.exit(fail ? 1 : 0);
