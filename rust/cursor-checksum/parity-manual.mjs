// Manual parity harness: original cursorChecksum.js vs rust/cursor-checksum.
// Run from rust/cursor-checksum/: node parity-manual.mjs
// Requires .cursorChecksum.orig.js next to the adapter — regenerate with:
//   git show HEAD~:js/9router/open-sse/utils/cursorChecksum.js > js/9router/open-sse/utils/.cursorChecksum.orig.js
// (pre-adapter revision)
//
// Date.now is stubbed so generateCursorChecksum is deterministic on BOTH
// sides (the adapter/index.cjs inject Date.now() into the Rust call).
import { createRequire } from 'node:module';
import { inspect } from 'node:util';
const require = createRequire(import.meta.url);

const FIXED = 1760000000123; // fixed epoch ms
const RealDate = Date;
globalThis.Date = new Proxy(RealDate, {
  get(t, p, r) {
    if (p === 'now') return () => FIXED;
    return Reflect.get(t, p, r);
  },
  construct(t, args) {
    return args.length ? new RealDate(...args) : new RealDate(FIXED);
  },
});

const orig = await import('../../js/9router/open-sse/utils/.cursorChecksum.orig.js');
const rust = await import('../../js/9router/open-sse/utils/cursorChecksum.js');

let pass = 0, fail = 0;
const fails = [];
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
function check(name, method, args) {
  const a = outcome(m => m[method](...args), orig);
  const b = outcome(m => m[method](...args), rust);
  if (show(a) === show(b)) { pass++; return; }
  fail++;
  if (fails.length < 60) fails.push({ name, args: inspect(args, { depth: 4 }).slice(0, 200), sa: show(a).slice(0, 300), sb: show(b).slice(0, 300) });
}

const S = v => v; // readability
const LONE = 'x\uD800y';
const ASTRAL = 'a\u{1F600}b';
const UNICODE = 'héllo wörld ✓ ';

const argPool = [
  undefined, null, true, false, 0, 1, -1, 1.5, -2.7, NaN, Infinity, -Infinity,
  '', 'a', 'abc', 'hello world', '::tok::part', UNICODE, ASTRAL, LONE,
  '  pad  ', '0x10', '1e3', 'null', 'undefined', 'true', '[1,2]',
  [], [1], [1, 2, 3], ['a', 'b'], [300, -1, 'x', [5], null, {}, true, 1.9],
  {}, { a: 1 }, { length: 0 }, { length: 2, 0: 104, 1: 105 },
  { length: '3', 0: 65, 1: 66, 2: 67 }, { length: -1 }, { length: 2.7, 0: 1 },
  new Uint8Array([1, 2, 3]), new Uint8Array([]), Buffer.from([9, 8, 7]),
  new Date(0), new Date('2020-01-01'), new Map([['a', 1]]), new Set([1, 2]),
  8n, -3n, 0n, 123n, Symbol ? undefined : undefined,
];
// drop the Symbol placeholder
argPool.pop();

// generateHashed64Hex(input, salt) — Date objects embed the host TZ name in
// Date#toString, unrepresentable on the wire; excluded here (kept for session).
const noDate = argPool.filter(a => !(a instanceof Date));
for (const a of noDate) {
  check('hashed1', 'generateHashed64Hex', [a]);
  check('hashed2', 'generateHashed64Hex', [a, '']);
  check('hashed3', 'generateHashed64Hex', [a, 'salt']);
  check('hashed4', 'generateHashed64Hex', ['in', a]);
  check('hashed5', 'generateHashed64Hex', [a, null]);
  check('hashed6', 'generateHashed64Hex', [a, undefined]);
  check('hashed7', 'generateHashed64Hex', [5, 3]);
  check('hashed8', 'generateHashed64Hex', [true, false]);
  check('hashed9', 'generateHashed64Hex', [null, 1]);
  check('hashed10', 'generateHashed64Hex', [[], {}]);
  check('hashed11', 'generateHashed64Hex', [[1, 2], [3]]);
  check('hashed12', 'generateHashed64Hex', [8n, 2n]);
  check('hashed13', 'generateHashed64Hex', [8n, 'x']);
  check('hashed14', 'generateHashed64Hex', ['x', 8n]);
  check('hashed15', 'generateHashed64Hex', [LONE, '']);
  check('hashed16', 'generateHashed64Hex', [UNICODE, ASTRAL]);
}

// generateSessionId(name)
for (const a of argPool) {
  check('session', 'generateSessionId', [a]);
}
check('session-empty', 'generateSessionId', []);
check('session-str', 'generateSessionId', ['']);

// generateCursorChecksum(machineId) — same Date exclusion.
for (const a of noDate) {
  check('checksum', 'generateCursorChecksum', [a]);
  check('checksum-undef', 'generateCursorChecksum', [undefined]);
}
check('checksum-empty', 'generateCursorChecksum', []);
check('checksum-str', 'generateCursorChecksum', ['machine-123']);
check('checksum-lone', 'generateCursorChecksum', [LONE]);
check('checksum-arr', 'generateCursorChecksum', [[1, 2]]);
check('checksum-num', 'generateCursorChecksum', [42]);
check('checksum-null', 'generateCursorChecksum', [null]);

console.log(`\n${pass} pass, ${fail} fail`);
for (const f of fails) {
  console.log('\nFAIL', f.name, f.args);
  console.log('  orig:', f.sa);
  console.log('  rust:', f.sb);
}
process.exit(fail ? 1 : 0);
