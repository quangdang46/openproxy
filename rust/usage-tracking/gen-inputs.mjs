// Generates inputs.jsonl for rust-anything record — record-codec markers.
// Covers the branches the generated corpus missed: token-field coercions,
// canonicalize fold paths, extractUsage format branches, mergeUsage rules,
// formatUsage claude path, estimateInputTokens stringify edges.
import { writeFileSync } from 'node:fs';

const enc = v => {
  if (v === undefined) return { $undefined: true };
  if (typeof v === 'string') {
    if (!v.isWellFormed()) return { $utf16: Array.from({ length: v.length }, (_, i) => v.charCodeAt(i)) };
    return v;
  }
  if (typeof v === 'number' && (!Number.isFinite(v) || Object.is(v, -0)))
    return { $num: Object.is(v, -0) ? '-0' : String(v) };
  if (typeof v === 'bigint') return { $bigint: String(v) };
  if (v instanceof Date) return { $date: Number.isNaN(v.getTime()) ? 'Invalid' : v.toISOString() };
  if (v instanceof Uint8Array && !(v instanceof Buffer)) return { $bytes: Array.from(v) };
  if (Buffer.isBuffer(v)) return { $buffer: Array.from(v) };
  if (v instanceof Map) return { $map: [...v].map(([k, x]) => [enc(k), enc(x)]) };
  if (v instanceof Set) return { $set: [...v].map(enc) };
  if (Array.isArray(v)) return v.map(enc);
  if (v && typeof v === 'object')
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, enc(x)]));
  return v;
};

const out = [];
const push = (fn, args) =>
  out.push(JSON.stringify({ fn, args: args.map(enc) }));

// ---------- normalizeUsage ----------
const nuBodies = [
  { prompt_tokens: 100, completion_tokens: 5, total_tokens: 105 },
  { prompt_tokens: '100', completion_tokens: '5.5', total_tokens: true },
  { prompt_tokens: [7], completion_tokens: null, total_tokens: 'abc' },
  { prompt_tokens: {}, completion_tokens: NaN, total_tokens: Infinity },
  { cache_read_input_tokens: 3, cache_creation_input_tokens: '4', cached_tokens: -0 },
  { reasoning_tokens: 2.5 },
  { prompt_tokens_details: { cached_tokens: 9 }, completion_tokens_details: { reasoning_tokens: 1 } },
  { prompt_tokens_details: 'x', completion_tokens_details: null },
  { prompt_tokens_details: [1], completion_tokens_details: {} },
  { input_tokens: 5, output_tokens: 6 },           // claude names — NOT picked up
  { prompt_tokens: undefined, completion_tokens: undefined },
  { prompt_tokens: '  42  ', completion_tokens: '0x10' },
  { prompt_tokens: 1e21, completion_tokens: -0 },
];
for (const b of nuBodies) push('normalizeUsage', [b]);

// ---------- canonicalizeUsage ----------
const czBodies = [
  {},
  { prompt_tokens: 100, completion_tokens: 10 },
  { input_tokens: 100, output_tokens: 10, cache_read_input_tokens: 20, cache_creation_input_tokens: 5 },
  { prompt_tokens: 100, completion_tokens: 10, cached_tokens: 30 },
  { prompt_tokens: 100, cached_tokens: 30, cache_creation_input_tokens: 5 },  // cached_tokens present → passthrough
  { prompt_tokens_details: { cached_tokens: 8, cache_creation_tokens: 3 }, completion_tokens: 4 },
  { cache_creation_input_tokens: 7, prompt_tokens: 10, completion_tokens: 2 }, // first-write, no cache_read
  { reasoning_tokens: 5, prompt_tokens: 1, completion_tokens: 1 },
  { reasoning_tokens: 0, prompt_tokens: 1, completion_tokens: 1 },
  { reasoning_tokens: -3, prompt_tokens: 1, completion_tokens: 1 },
  { prompt_tokens: '50', completion_tokens: '10', cached_tokens: '5' },
  { prompt_tokens: null, input_tokens: 40, output_tokens: 6 },
  { completion_tokens: undefined, output_tokens: 6, prompt_tokens: 3 },
  // idempotency: canonical output re-fed
  { prompt_tokens: 125, completion_tokens: 10, total_tokens: 135, cached_tokens: 20, cache_creation_input_tokens: 5 },
];
for (const b of czBodies) push('canonicalizeUsage', [b]);

// ---------- hasValidUsage ----------
const hvBodies = [
  { prompt_tokens: 1 }, { completion_tokens: 0.5 }, { total_tokens: 100 },
  { input_tokens: 3 }, { output_tokens: 2 }, { promptTokenCount: 7 }, { candidatesTokenCount: 1 },
  { prompt_tokens: '5' }, { prompt_tokens: 0 }, { prompt_tokens: -1 }, { prompt_tokens: NaN },
  { prompt_tokens: null }, {}, [], [1], 'x',
];
for (const b of hvBodies) push('hasValidUsage', [b]);

// ---------- extractUsage ----------
const exChunks = [
  // claude message_start / message_delta
  { type: 'message_start', message: { usage: { input_tokens: 100, output_tokens: 1, cache_read_input_tokens: 20, cache_creation_input_tokens: 5 } } },
  { type: 'message_delta', usage: { input_tokens: 0, output_tokens: 42 } },
  { type: 'message_delta', usage: { output_tokens: 42 } },
  { type: 'message_start', message: { usage: 'x' } },
  { type: 'message_start', message: {} },
  { type: 'message_start' },
  // responses api
  { type: 'response.completed', response: { usage: { input_tokens: 10, output_tokens: 5, input_tokens_details: { cached_tokens: 3 }, output_tokens_details: { reasoning_tokens: 2 } } } },
  { type: 'response.done', response: { usage: { prompt_tokens: 8, completion_tokens: 4 } } },
  { type: 'response.completed', response: {} },
  { type: 'response.completed' },
  // openai chat
  { usage: { prompt_tokens: 100, completion_tokens: 20, prompt_tokens_details: { cached_tokens: 10 }, completion_tokens_details: { reasoning_tokens: 3 }, prompt_cache_hit_tokens: 7 } },
  { usage: { prompt_tokens: 100, completion_tokens: 20, prompt_cache_hit_tokens: 7 } },
  { usage: { prompt_tokens: null, completion_tokens: 5 } },
  { usage: { prompt_tokens: undefined, completion_tokens: 5 } },
  { usage: { prompt_tokens: 0, completion_tokens: 0 } },
  { usage: { prompt_tokens_details: { cached_tokens: 0 }, prompt_tokens: 5, prompt_cache_hit_tokens: 9 } },
  { usage: 'x' }, { usage: null }, { usage: [1] },
  // gemini
  { usageMetadata: { promptTokenCount: 10, candidatesTokenCount: 5, totalTokenCount: 15, cachedContentTokenCount: 2, thoughtsTokenCount: 1 } },
  { response: { usageMetadata: { promptTokenCount: 3, candidatesTokenCount: 1 } } },
  { usageMetadata: null, response: { usageMetadata: { promptTokenCount: 4 } } },
  { usageMetadata: 0, response: { usageMetadata: { promptTokenCount: 4 } } },
  { usageMetadata: { promptTokenCount: '7' } },
  // ollama
  { done: true, prompt_eval_count: 100, eval_count: 20, prompt_eval_cached_count: 10 },
  { done: true, prompt_eval_count: 100, eval_count: '20' },
  { done: true, prompt_eval_count: 100 },
  { done: 'true', prompt_eval_count: 100, eval_count: 20 },
  { done: true, prompt_eval_count: '100', eval_count: 20 },
  { done: true },
  // misc
  { type: 'message_start', usage: { prompt_tokens: 1 } },
  'x', 5, null, [], {},
];
for (const c of exChunks) push('extractUsage', [c]);

// ---------- mergeUsage ----------
const mgPairs = [
  [{ prompt_tokens: 5 }, { prompt_tokens: 9, completion_tokens: 1 }],
  [{ prompt_tokens: 5 }, { prompt_tokens: 3 }],
  [{ prompt_tokens: 5 }, { prompt_tokens: '9' }],          // string → skipped
  [{ prompt_tokens: 5 }, { prompt_tokens: NaN }],
  [{ prompt_tokens: NaN }, { prompt_tokens: 3 }],
  [{ prompt_tokens: -0 }, { prompt_tokens: 0 }],
  [{ a: 1 }, { a: { nested: true }, b: [1] }],
  [{ a: { x: 1 } }, { a: { y: 2 } }],
  [{ '0': 'a', '2': 'c' }, { '1': 'b', '10': 'z' }],          // integer-key ordering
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
];
for (const [a, b] of mgPairs) push('mergeUsage', [a, b]);

// ---------- addBufferToUsage ----------
const abBodies = [
  { input_tokens: 100, output_tokens: 5 },
  { prompt_tokens: 100, completion_tokens: 5 },
  { prompt_tokens: 100, completion_tokens: 5, total_tokens: 999 },
  { prompt_tokens: 100 },
  { input_tokens: 100, prompt_tokens: 50, total_tokens: 10 },
  { input_tokens: '100', prompt_tokens: '50', completion_tokens: '5' },
  { input_tokens: [5], prompt_tokens: { x: 1 } },
  { input_tokens: null, prompt_tokens: false },
  { input_tokens: undefined, total_tokens: undefined },
  { input_tokens: -0, prompt_tokens: -0, completion_tokens: -0 },
  { input_tokens: NaN, prompt_tokens: Infinity },
  { total_tokens: 7, completion_tokens: 3 },                  // no prompt → total += 2000 only
  { prompt_tokens: 1, completion_tokens: 2, extra: 'keep' },
];
for (const b of abBodies) push('addBufferToUsage', [b]);

// ---------- filterUsageForFormat ----------
const ffPairs = [
  [{ prompt_tokens: 1, completion_tokens: 2, total_tokens: 3, cached_tokens: 4, reasoning_tokens: 5,
     prompt_tokens_details: { a: 1 }, completion_tokens_details: { b: 2 }, estimated: true,
     input_tokens: 9, extra: 'x' }, 'openai'],
  [{ prompt_tokens: 1, completion_tokens: 2, total_tokens: 3, input_tokens: 9, output_tokens: 8,
     cache_read_input_tokens: 7, cache_creation_input_tokens: 6, estimated: true }, 'claude'],
  [{ promptTokenCount: 1, candidatesTokenCount: 2, totalTokenCount: 3, cachedContentTokenCount: 4,
     thoughtsTokenCount: 5, prompt_tokens: 9, estimated: true }, 'gemini'],
  [{ promptTokenCount: 1, candidatesTokenCount: 2, prompt_tokens: 9 }, 'gemini-cli'],
  [{ promptTokenCount: 1, candidatesTokenCount: 2, prompt_tokens: 9 }, 'antigravity'],
  [{ input_tokens: 1, output_tokens: 2, input_tokens_details: { c: 1 }, output_tokens_details: { r: 1 },
     prompt_tokens: 9, estimated: true }, 'openai-responses'],
  [{ input_tokens: 1, output_tokens: 2, input_tokens_details: { c: 1 } }, 'openai-response'],
  [{ prompt_tokens: 1, input_tokens: 2, promptTokenCount: 3 }, 'openai'],
  [{ prompt_tokens: 1, input_tokens: 2, promptTokenCount: 3 }, 'weird-format'],
  [{ prompt_tokens: 1, input_tokens: 2 }, 'default'],
  [{ prompt_tokens: 1 }, ['claude']],
  [{ promptTokenCount: 1 }, ['gemini-cli']],
  [{ prompt_tokens: 1 }, {}],
  [{ prompt_tokens: 1 }, true],
  [{ prompt_tokens: 1 }, null],
  [{ prompt_tokens: 1 }, 5],
  [{ prompt_tokens: 1 }, ''],
];
for (const [u, f] of ffPairs) push('filterUsageForFormat', [u, f]);
// proto-member keys → TypeError throws (recorded as error cases)
for (const k of ['__proto__', 'constructor', 'toString', 'hasOwnProperty', 'valueOf']) {
  push('filterUsageForFormat', [{ prompt_tokens: 1 }, k]);
}

// ---------- formatUsage / estimateUsage ----------
push('formatUsage', [100, 50, 'claude']);
push('formatUsage', [100, 50, 'openai']);
push('formatUsage', [100, 50, 'gemini']);
push('formatUsage', [-0, -0, 'claude']);
push('formatUsage', [NaN, Infinity, 'claude']);
push('estimateUsage', [{ messages: [{ content: 'hello world' }] }, 100, 'claude']);
push('estimateUsage', [{ messages: [{ content: 'hello world' }] }, 100]);
push('estimateUsage', [{ a: 'b'.repeat(40) }, 8, 'openai-responses']);
push('estimateUsage', [null, -5, 'claude']);
push('estimateUsage', [[1, 2, 3], 40, 'claude']);

// ---------- estimateInputTokens ----------
const eitBodies = [
  { a: 'b' },
  { nested: { deep: [1, 'x', true, null] } },
  { 'key with "quotes"': 'va\\lue\nnewline\ttab' },
  { unicode: 'héllo → ', emoji: '🎉' },
  { lone: 'lone\uD800surrogate' },
  { undef: undefined, keep: 1 },
  { arr: [undefined, null, 1] },
  { nested_undef: { a: undefined, b: 2 } },
  { n: NaN, i: Infinity, ninf: -Infinity, nz: -0 },
  { big: 1e21, small: 5e-324, neg: -7 },
  new Date('2025-01-02T03:04:05.000Z'),
  new Map([['a', 1]]),
  new Set([1, 2]),
  new Uint8Array([1, 2, 300, -1, 1.5]),
  Buffer.from([72, 105]),
  'x', 5, true, null, [], {},
  10n,                                   // bigint body → stringify throws → 0
  { nested_big: 10n },                   // nested bigint → throws → 0
  { $undef_marker: undefined },
];
for (const b of eitBodies) push('estimateInputTokens', [b]);

// ---------- estimateOutputTokens ----------
for (const c of [100, 101, 102, 103, 104, 0, -1, '40', 'abc', NaN, Infinity, -Infinity, -0, 0.5, 3.9, 4.1]) {
  push('estimateOutputTokens', [c]);
}

writeFileSync(new URL('./inputs.jsonl', import.meta.url), out.join('\n') + '\n');
console.log(`wrote ${out.length} cases`);
