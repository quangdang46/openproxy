// Fuzz parity: random usage-ish values through both impls, all 11 exports.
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
// deepStrictEqual treats two Invalid Dates as unequal (NaN time, distinct
// references) even when both sides are semantically identical — normalize
// Dates to a comparable sentinel before comparing.
const norm = (v) => {
  if (v instanceof Date) return { $d: Number.isNaN(v.getTime()) ? 'Invalid' : v.getTime() };
  if (Array.isArray(v)) return v.map(norm);
  if (v instanceof Map) return new Map([...v].map(([k, x]) => [norm(k), norm(x)]));
  if (v instanceof Set) return new Set([...v].map(norm));
  if (v && typeof v === 'object' && Object.getPrototypeOf(v) === Object.prototype)
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, norm(x)]));
  return v;
};
function eq(a, b) {
  try { assert.deepStrictEqual(norm(a), norm(b)); return true; } catch { return false; }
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

const N = 80000;
let pass = 0, fail = 0;
const fails = [];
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
  if (eq(got, w)) { pass++; continue; }
  fail++;
  if (fails.length < 12)
    fails.push({ i, fn, args: inspect(args, { depth: 4, maxStringLength: 120 }), got: inspect(got, { depth: 4 }), want: inspect(w, { depth: 4 }) });
}
console.log(`fuzz parity: ${pass}/${N} pass, ${fail} fail`);
for (const f of fails) console.log(JSON.stringify(f));
process.exit(fail ? 1 : 0);
