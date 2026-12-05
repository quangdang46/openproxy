// Manual parity harness: original usageTracking.js vs Rust adapter.
// Replays every inputs.jsonl case (marker-revived) plus per-function edge
// cases plain JSON can't express (Map/Set/Date/bytes/bigint/lone surrogates).
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const orig = await import('../../js/9router/open-sse/utils/.usageTracking.orig.js');
const adapter = await import('../../js/9router/open-sse/utils/usageTracking.js');

let pass = 0, fail = 0;
const fails = [];

function outcome(fn, args) {
  try { return { ok: true, value: adapter[fn](...args) }; }
  catch (e) { return { ok: false, error: e?.constructor?.name + ': ' + (e?.message ?? String(e)) }; }
}
function want(fn, args) {
  try { return { ok: true, value: orig[fn](...args) }; }
  catch (e) { return { ok: false, error: e?.constructor?.name + ': ' + (e?.message ?? String(e)) }; }
}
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
function check(tag, fn, args) {
  const got = outcome(fn, args);
  const w = want(fn, args);
  if (eq(got, w)) { pass++; return; }
  fail++;
  if (fails.length < 25) fails.push({ tag, fn, args: JSON.stringify(args, (k, v) => typeof v === 'bigint' ? v.toString() + 'n' : v)?.slice(0, 300), got, want: w });
}

// marker revival (same codec as gen-inputs.mjs / cline-envelope)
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

// 1) replay recorded curated inputs verbatim
const inputs = readFileSync(new URL('./inputs.jsonl', import.meta.url), 'utf8')
  .trim().split('\n').map((l) => JSON.parse(l));
for (const c of inputs) {
  check('inputs', c.fn, c.args.map(revive));
}

// 2) marker-type bodies across the object-taking functions
const weird = [
  undefined, null, 0, -0, NaN, Infinity, -Infinity, '', 'x', 'lone\uD800',
  true, false, 5, 1.5, 10n, 0n, [], [1, 2], {}, { a: 1 },
  new Date('2025-01-02T03:04:05.000Z'), new Date('invalid'),
  new Map([['a', 1]]), new Set([1, 2]),
  new Uint8Array([1, 2, 300]), Buffer.from([72, 105]),
  Object.create(null),
];
const unary = ['addBufferToUsage', 'normalizeUsage', 'canonicalizeUsage',
  'hasValidUsage', 'extractUsage', 'estimateInputTokens'];
for (const fn of unary) for (const b of weird) check('unary-weird', fn, [b]);

// 3) estimateOutputTokens scalar matrix
for (const c of [100, 101, 104, 105, 0, -1, '40', 'abc', NaN, Infinity, -Infinity,
  -0, 0.5, 3.9, 4.1, null, undefined, true, [], {}, 10n, 'lone\uD800']) {
  check('eot', 'estimateOutputTokens', [c]);
}

// 4) formatUsage / estimateUsage targetFormat matrix (incl. coercion edges)
const fmts = ['claude', 'openai', 'gemini', 'openai-responses', 'openai-response',
  'gemini-cli', 'antigravity', 'default', '', 'weird', '__proto__', 'constructor',
  'toString', 'toLocaleString', '__defineGetter__', null, undefined, 5, true, {},
  [], ['claude'], new String('claude'), 'lone\uD800', 'CLAUDE'];
for (const f of fmts) {
  check('formatUsage-fmt', 'formatUsage', [100, 50, f]);
  check('estimateUsage-fmt', 'estimateUsage', [{ messages: [{ content: 'hi' }] }, 100, f]);
}
// non-number token args
for (const [a, b] of [[ 'x', 5], [5, 'x'], [null, 5], [5, null], [NaN, Infinity],
  [-0, -0], [1e21, 5e-324], [10n, 5], [undefined, 5]]) {
  check('formatUsage-num', 'formatUsage', [a, b, 'claude']);
  check('formatUsage-num', 'formatUsage', [a, b, 'openai']);
}
// estimateUsage contentLength weirdness
for (const c of ['40', 'abc', null, undefined, NaN, 10n, [], {}]) {
  check('estimateUsage-cl', 'estimateUsage', [{ a: 1 }, c, 'openai']);
}

// 5) mergeUsage pair matrix incl. key-order and exotic values
const mergePairs = [
  [{ prompt_tokens: 5 }, { prompt_tokens: 9 }],
  [{ prompt_tokens: 5 }, { prompt_tokens: '9' }],
  [{ prompt_tokens: 5 }, { prompt_tokens: NaN }],
  [{ a: 1 }, { a: { nested: true }, b: [1] }],
  [{ '0': 'a', '2': 'c' }, { '1': 'b', '10': 'z' }],
  [{ prompt_tokens: 5 }, { extra: undefined }],
  [{ prompt_tokens: 5 }, { extra: null }],
  [{ prompt_tokens: 5 }, { extra: false }],
  [{ prompt_tokens: 5 }, { extra: 0 }],
  [{}, { prompt_tokens: 7 }],
  [null, { prompt_tokens: 7 }],
  [{ prompt_tokens: 7 }, null],
  [0, { prompt_tokens: 7 }],
  [{ prompt_tokens: 7 }, 0],
  ['x', { prompt_tokens: 7 }],
  [{ prompt_tokens: 7 }, 'x'],
  [[1, 2], { '0': 9, prompt_tokens: 3 }],
  [{ prompt_tokens: 5 }, [10, 20]],
  [new Map([['a', 1]]), { a: 2 }],
  [{ a: 1 }, new Set([1])],
  [{ a: 1 }, Buffer.from([1])],
  [{ a: 1 }, new Date(0)],
];
for (const [a, b] of mergePairs) check('merge', 'mergeUsage', [a, b]);

// 6) extractUsage branch spot-checks with marker values inside chunks
const chunks = [
  { type: 'message_start', message: { usage: { input_tokens: '10', output_tokens: 5n, cache_read_input_tokens: NaN } } },
  { type: 'message_delta', usage: { input_tokens: null, output_tokens: undefined } },
  { type: 'response.completed', response: { usage: { input_tokens: [], output_tokens: {}, input_tokens_details: { cached_tokens: 'x' } } } },
  { usage: { prompt_tokens: '100', completion_tokens: true, prompt_tokens_details: { cached_tokens: -0 }, prompt_cache_hit_tokens: '7' } },
  { usageMetadata: { promptTokenCount: '10', candidatesTokenCount: NaN, thoughtsTokenCount: 10n } },
  { done: true, prompt_eval_count: '100', eval_count: 2.5, prompt_eval_cached_count: null },
  { done: true, prompt_eval_count: 10n, eval_count: 5 },
];
for (const c of chunks) check('extract', 'extractUsage', [c]);

// 7) filterUsageForFormat proto-member + coercion keys
const fuPairs = [
  [{ prompt_tokens: 1 }, 'claude'],
  [{ input_tokens: 1 }, ['claude']],
  [{ prompt_tokens: 1 }, new String('claude')],
  [{ prompt_tokens: 1 }, { toString: () => 'claude' }],
  [{ promptTokenCount: 1 }, 'gemini-cli'],
  [{ input_tokens: 1 }, 'openai-response'],
  [{ input_tokens: 1 }, 'OPENAI-RESPONSES'],
];
for (const [u, f] of fuPairs) check('filter', 'filterUsageForFormat', [u, f]);
for (const k of ['__proto__', 'constructor', 'toString', 'toLocaleString',
  '__defineGetter__', 'isPrototypeOf', 'propertyIsEnumerable', 'valueOf',
  '__lookupSetter__', 'hasOwnProperty', '__defineSetter__', '__lookupGetter__']) {
  check('filter-proto', 'filterUsageForFormat', [{ prompt_tokens: 1 }, k]);
}

console.log(`manual parity: ${pass} pass, ${fail} fail`);
for (const f of fails) console.log(JSON.stringify(f));
process.exit(fail ? 1 : 0);
