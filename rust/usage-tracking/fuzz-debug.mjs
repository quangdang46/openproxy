// Debug: rerun fuzz seed, dump first differing path per fail.
import assert from 'node:assert/strict';
import { inspect } from 'node:util';

const orig = await import('../../js/9router/open-sse/utils/.usageTracking.orig.js');
const adapter = await import('../../js/9router/open-sse/utils/usageTracking.js');

let seed = 0x9e3779b9;
const rand = () => (seed = (seed * 1664525 + 1013904223) >>> 0) / 4294967296;
const ri = (n) => Math.floor(rand() * n);
const pick = (a) => a[ri(a.length)];

function outcome(fn, args) {
  try { return { ok: true, value: adapter[fn](...args) }; }
  catch (e) { return { ok: false, error: e?.constructor?.name + ': ' + (e?.message ?? String(e)) }; }
}
function want(fn, args) {
  try { return { ok: true, value: orig[fn](...args) }; }
  catch (e) { return { ok: false, error: e?.constructor?.name + ': ' + (e?.message ?? String(e)) }; }
}

const scalarPool = [undefined, null, true, false, 0, -0, 1, -1, 0.5, -2.5, NaN,
  Infinity, -Infinity, '', ' ', 'x', '0', '10', 'abc', '  7  ', '0x10',
  [], {}, [1], { a: 1 }, 10n, 0n, -5n, 'lone\uD800', new Date(0), new Date('x'),
  new Map([['k', 1]]), new Set([1]), new Uint8Array(2), Buffer.from('hi'),
  'prompt_tokens', 'claude', 'openai', 'gemini', '__proto__', 'constructor'];
const usageKeys = ['prompt_tokens', 'completion_tokens', 'total_tokens',
  'cached_tokens', 'reasoning_tokens', 'input_tokens', 'output_tokens',
  'cache_read_input_tokens', 'cache_creation_input_tokens',
  'prompt_tokens_details', 'completion_tokens_details',
  'promptTokenCount', 'candidatesTokenCount', 'totalTokenCount',
  'cachedContentTokenCount', 'thoughtsTokenCount',
  'input_tokens_details', 'output_tokens_details',
  'estimated', 'type', 'done', 'prompt_eval_count', 'eval_count',
  'prompt_eval_cached_count', 'message', 'response', 'usage', 'usageMetadata'];

function randValue(depth) {
  if (depth <= 0 || rand() < 0.45) return pick(scalarPool);
  if (rand() < 0.5) {
    return Array.from({ length: ri(4) }, () => randValue(depth - 1));
  }
  const o = {};
  const n = ri(5);
  for (let i = 0; i < n; i++) o[pick(usageKeys) + (ri(4) ? '' : String(ri(9)))] = randValue(depth - 1);
  return o;
}

const fns = ['addBufferToUsage', 'filterUsageForFormat', 'normalizeUsage',
  'canonicalizeUsage', 'hasValidUsage', 'extractUsage', 'mergeUsage',
  'estimateInputTokens', 'estimateOutputTokens', 'formatUsage', 'estimateUsage'];

function firstDiff(a, b, path) {
  if (Object.is(a, b)) return null;
  if (typeof a !== typeof b) return `${path}: typeof ${typeof a} vs ${typeof b} (${inspect(a)} vs ${inspect(b)})`;
  if (a === null || b === null || typeof a !== 'object')
    return `${path}: ${inspect(a)} vs ${inspect(b)}`;
  if (a instanceof Date || b instanceof Date)
    return a instanceof Date && b instanceof Date && a.getTime() === b.getTime() ? null
      : `${path}: Date ${a} vs ${b}`;
  if (ArrayBuffer.isView(a) || ArrayBuffer.isView(b))
    return Buffer.from(a.buffer ?? a).equals(Buffer.from(b.buffer ?? b)) ? null
      : `${path}: bytes differ`;
  if (a instanceof Map || b instanceof Map) {
    if (!(a instanceof Map) || !(b instanceof Map) || a.size !== b.size) return `${path}: Map`;
    for (const [k, v] of a) {
      const d = firstDiff(v, b.get(k), `${path}.get(${inspect(k)})`);
      if (d) return d;
    }
    return null;
  }
  if (a instanceof Set || b instanceof Set) {
    if (!(a instanceof Set) || !(b instanceof Set) || a.size !== b.size) return `${path}: Set`;
    const bb = [...b];
    let i = 0;
    for (const v of a) { const d = firstDiff(v, bb[i++], `${path}.set[${i}]`); if (d) return d; }
    return null;
  }
  if (Object.getPrototypeOf(a) !== Object.getPrototypeOf(b))
    return `${path}: proto ${Object.getPrototypeOf(a)} vs ${Object.getPrototypeOf(b)}`;
  const ka = Reflect.ownKeys(a), kb = Reflect.ownKeys(b);
  if (ka.length !== kb.length) return `${path}: keys ${inspect(ka)} vs ${inspect(kb)}`;
  for (const k of ka) {
    if (!kb.includes(k)) return `${path}: missing key ${String(k)}`;
    const d = firstDiff(a[k], b[k], `${path}.${String(k)}`);
    if (d) return d;
  }
  return null;
}

const N = 80000;
const seen = new Map();
let pass = 0, fail = 0;
const cats = {};
for (let i = 0; i < N; i++) {
  const fn = pick(fns);
  let args;
  switch (fn) {
    case 'mergeUsage': args = [randValue(3), randValue(3)]; break;
    case 'filterUsageForFormat': args = [randValue(3), pick(scalarPool)]; break;
    case 'estimateOutputTokens': args = [pick(scalarPool)]; break;
    case 'formatUsage': args = [pick(scalarPool), pick(scalarPool), pick(scalarPool)]; break;
    case 'estimateUsage': args = [randValue(3), pick(scalarPool), rand() < 0.3 ? undefined : pick(scalarPool)]; break;
    default: args = [randValue(3)];
  }
  const got = outcome(fn, args);
  const w = want(fn, args);
  let d = null;
  try { assert.deepStrictEqual(got, w); } catch { d = firstDiff(got, w, '$'); }
  if (!d) { pass++; continue; }
  fail++;
  const cat = d.split(':')[0].replace(/\$\.?/, '') || d.slice(0, 40);
  const key = fn + ' :: ' + d.slice(0, 90);
  cats[key] = (cats[key] ?? 0) + 1;
  if (!seen.has(key) && seen.size < 15) {
    seen.set(key, { i, fn, args: inspect(args, { depth: 5, maxStringLength: 100 }), got: inspect(got, { depth: 5 }), want: inspect(w, { depth: 5 }), diff: d });
  }
}
console.log(`fuzz parity: ${pass}/${N} pass, ${fail} fail`);
for (const [k, c] of Object.entries(cats).sort((a, b) => b[1] - a[1]).slice(0, 20)) console.log(c, k);
for (const f of seen.values()) console.log(JSON.stringify(f));
