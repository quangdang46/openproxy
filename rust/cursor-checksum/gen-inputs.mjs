// Generates inputs.jsonl for rust-anything record — record-codec markers.
// generateCursorChecksum is NOT recorded: every output embeds Date.now()
// (the cipher timestamp), so no case is deterministic. It is covered by
// parity-manual.mjs / fuzz-parity.mjs under a stubbed Date instead.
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
  if (v && typeof v === 'object') {
    const o = {};
    for (const [k, x] of Object.entries(v)) {
      if (!k.isWellFormed()) continue;
      o[k] = enc(x);
    }
    return o;
  }
  return v;
};

const lines = [];
const push = (fn, args) => lines.push(JSON.stringify({ fn, args: args.map(enc) }));

const argPool = [
  undefined, null, true, false, 0, 1, -1, 1.5, -2.7, NaN, Infinity, -Infinity,
  '', 'a', 'abc', 'hello world', '::tok::part', 'héllo wörld ✓ ',
  'a\u{1F600}b', 'x\uD800y', '  pad  ', '0x10', '1e3', 'null', 'undefined',
  'true', '[1,2]', 'very long '.repeat(5),
  [], [1], [1, 2, 3], ['a', 'b'], [300, -1, 'x', [5], null, {}, true, 1.9],
  {}, { a: 1 }, { length: 0 }, { length: 2, 0: 104, 1: 105 },
  { length: '3', 0: 65, 1: 66, 2: 67 }, { length: -1 }, { length: 2.7, 0: 1 },
  { length: '2' }, { length: 'abc' }, { length: 20 },
  new Uint8Array([1, 2, 3]), new Uint8Array([]), Buffer.from([9, 8, 7]),
  new Map([['a', 1]]), new Set([1, 2]),
  8n, -3n, 0n, 123n,
];
// Date args embed host TZ name in string-concat positions — skip for hashed.

// ---------- generateHashed64Hex (deterministic) ----------
for (const a of argPool) {
  push('generateHashed64Hex', [a]);
  push('generateHashed64Hex', [a, '']);
  push('generateHashed64Hex', [a, 'salt']);
  push('generateHashed64Hex', ['in', a]);
  push('generateHashed64Hex', [a, null]);
  push('generateHashed64Hex', [a, undefined]);
}
for (const [x, y] of [[5, 3], [true, false], [null, 1], [[], {}], [[1, 2], [3]],
  [8n, 2n], [8n, 'x'], ['x', 8n], [1.5, -0.5], [NaN, Infinity], [-0, 's'],
  ['x\uD800y', ''], ['', '\uD800'], [Buffer.from([1]), 'z'], [new Uint8Array([65]), 'q']]) {
  push('generateHashed64Hex', [x, y]);
}

// ---------- generateSessionId (deterministic) ----------
for (const a of argPool) {
  push('generateSessionId', [a]);
}
push('generateSessionId', []);
push('generateSessionId', ['']);
push('generateSessionId', ['auth-token-12345']);
push('generateSessionId', ['héllo wörld']);
push('generateSessionId', ['a\u{1F600}b']);
push('generateSessionId', ['x\uD800y']);
push('generateSessionId', [new Date(0)]);
push('generateSessionId', [[65, 66, 67]]);
push('generateSessionId', [{ length: 3, 0: 104, 1: 105, 2: 33 }]);

writeFileSync(new URL('./inputs.jsonl', import.meta.url), lines.join('\n') + '\n');
console.log(`${lines.length} cases`);
