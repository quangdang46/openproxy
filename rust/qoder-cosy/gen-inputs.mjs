// Generates inputs.jsonl for `rust-anything record rust/qoder-cosy --inputs`.
// Every case that can consume OS entropy carries an explicit `entropy` arg
// (`{uuids, now, rsaBytes}`) so the oracle (oracle.mjs) and the Rust port
// see identical randomness. Deterministic paths (deriveMachineId with a
// truthy seed, buildCosyHeaders error throws) omit it.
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
const push = (fn, args) => out.push(JSON.stringify({ fn, args: args.map(enc) }));

// --- entropy fixtures ---------------------------------------------------------
// 109 nonzero PS bytes (k=128, msg=16 → PS = 128-3-16 = 109).
const rsaBytes = (seed = 11) =>
  Array.from({ length: 109 }, (_, i) => ((i * 37 + seed) % 255) + 1);
const ent = (over = {}) => ({
  uuids: [
    '11111111-2222-4333-8444-555555555555',
    'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee',
    '01234567-89ab-4def-8abc-def012345678',
    'fedcba98-7654-4cba-8fed-cba987654321',
  ],
  now: 1735689600000, // 2025-01-01T00:00:00.000Z
  rsaBytes: rsaBytes(),
  ...over,
});

// --- generateMachineId ---------------------------------------------------------
for (const uuids of [
  ['11111111-2222-4333-8444-555555555555'],
  ['not-a-uuid-but-long-enough-16chars'],
  ['x'], // short uuid: slice(0,16) semantics only matter for aesKey, not here
]) {
  push('generateMachineId', [ent({ uuids })]);
}

// --- deriveMachineId -----------------------------------------------------------
// Truthy seeds: deterministic, no entropy needed.
for (const seed of [
  'user-123',
  'user@example.com',
  'a'.repeat(200),
  'lone\uD800surrogate',
  12345,
  0.5,
  true,
  {},
  [],
  [1, 2],
  { toString: undefined }, // own key present but undefined -> "[object Object]"? (see note)
]) {
  push('deriveMachineId', [seed]);
}
// Falsy seeds -> generateMachineId() -> consumes uuids[0].
for (const seed of ['', 0, -0, false, null, undefined, NaN, 0n]) {
  push('deriveMachineId', [seed, ent()]);
}

// --- buildCosyHeaders ------------------------------------------------------------
const URLS = [
  'https://api.example.com/algo/v2/chat',
  'https://api.example.com/v1/models?x=1',
  'http://h/algo',               // strips "/algo" -> ""
  'http://h/algofoo',            // startsWith("/algo") -> "foo"
  'http://h/ALGO/x',             // case-sensitive -> unchanged
  'not a url',
  '',
  'http://[::1]/p',
  12345,
  null,
  undefined,
  {},
];
const BODIES = [
  Buffer.from('hello world'),
  Buffer.alloc(0),
  'plain string body',
  'latin1---ÿ',              // >0xFF chars exercise the & 0xff truncation
  '',
  new Uint8Array([1, 2, 250, 255]),
  [1, 2, 300, -1, 'x', null, undefined],
  { length: 4, 0: 65, 1: 'B', 2: 0x1ff, 3: -3 },
  { length: '3' },               // non-number length -> empty buffer
  { type: 'Buffer', data: [72, 105] },
  null,
  undefined,
  0,
  false,
  3.7,
  {},
];
const CREDS = [
  { userId: 'user-1', authToken: 'dt-token-abc' },
  { userId: 'user-1', authToken: 'dt-token-abc', name: 'Alice', email: 'a@b.c' },
  { userId: 'user-1', authToken: 'dt-token-abc', machineId: 'mid-fixed-1234' },
  { userId: 'user-1', authToken: 'dt-token-abc', machineId: '', name: 0, email: false },
  { userId: 12345, authToken: 'tok' },
  { userId: 'u\uD800lone', authToken: 'tok' },
  { userId: '', authToken: 'tok' },                    // -> throw user id
  { authToken: 'tok' },                               // -> throw user id
  { userId: 'u', authToken: '' },                      // -> throw auth token
  { userId: 'u' },                                     // -> throw auth token
  { userId: 'u', authToken: 't', extra: { nested: [1, 2] } },
  null,
  undefined,
  'not-an-object',
];

// Full matrix would be 11*16*14 = 2464 — too many; sample systematically:
// every creds case × a rotating slice of bodies × rotating slice of urls.
for (let ci = 0; ci < CREDS.length; ci++) {
  for (let bi = 0; bi < BODIES.length; bi += 3) {
    for (let ui = 0; ui < URLS.length; ui += 4) {
      push('buildCosyHeaders', [
        BODIES[bi],
        URLS[ui],
        CREDS[ci],
        ent({ rsaBytes: rsaBytes(11 + ci) }),
      ]);
    }
  }
}
// Extra targeted cases: each body type with the canonical creds/url.
for (const body of BODIES) {
  push('buildCosyHeaders', [
    body,
    'https://api.example.com/algo/v2/chat',
    { userId: 'user-1', authToken: 'dt-token-abc', name: 'Alice', email: 'a@b.c', machineId: 'mid-x' },
    ent({ rsaBytes: rsaBytes(99) }),
  ]);
}
// machineId falsy variants consume uuid#3 — verify ordering.
for (const machineId of [undefined, null, 0, false, '']) {
  push('buildCosyHeaders', [
    Buffer.from('x'),
    'https://api.example.com/v1/models',
    { userId: 'u', authToken: 't', machineId },
    ent({ rsaBytes: rsaBytes(7) }),
  ]);
}
// creds edge: userId/authToken exotic truthy/falsy.
for (const [userId, authToken] of [
  [0, 't'], [-0, 't'], [NaN, 't'], [false, 't'], [true, 't'],
  ['u', 0], ['u', NaN], ['u', false], ['u', {}], ['u', []],
]) {
  push('buildCosyHeaders', [
    'b',
    'https://h/p',
    { userId, authToken },
    ent({ rsaBytes: rsaBytes(5) }),
  ]);
}

writeFileSync(new URL('./inputs.jsonl', import.meta.url), out.join('\n') + '\n');
console.log(`wrote ${out.length} cases`);
