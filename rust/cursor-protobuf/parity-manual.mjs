// Manual parity harness: original cursorProtobuf.js vs rust/cursor-protobuf.
// Run from rust/cursor-protobuf/: node parity-manual.mjs
// Requires .cursorProtobuf.orig.js next to the adapter — regenerate with:
//   git show HEAD:js/9router/open-sse/utils/cursorProtobuf.js > js/9router/open-sse/utils/.cursorProtobuf.orig.js
import { inspect } from 'node:util';

const orig = await import('../../js/9router/open-sse/utils/.cursorProtobuf.orig.js');
const rust = await import('../../js/9router/open-sse/utils/cursorProtobuf.js');

function deepEq(a, b) {
  if (Object.is(a, b)) return true;
  if (typeof a === 'number' && typeof b === 'number' && Number.isNaN(a) && Number.isNaN(b)) return true;
  if (a instanceof Map || b instanceof Map) {
    if (!(a instanceof Map && b instanceof Map) || a.size !== b.size) return false;
    const ea = [...a.entries()], eb = [...b.entries()];
    return ea.every(([k, v], i) => deepEq(k, eb[i][0]) && deepEq(v, eb[i][1]));
  }
  if (a instanceof Set || b instanceof Set) {
    if (!(a instanceof Set && b instanceof Set) || a.size !== b.size) return false;
    return [...a].every(x => [...b].some(y => deepEq(x, y)));
  }
  if (Array.isArray(a) || Array.isArray(b)) {
    return Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((x, i) => deepEq(x, b[i]));
  }
  const aView = ArrayBuffer.isView(a), bView = ArrayBuffer.isView(b);
  if (aView || bView) {
    if (!(aView && bView) || a.constructor !== b.constructor || a.length !== b.length) return false;
    return [...a].every((x, i) => x === b[i]);
  }
  if (a instanceof Date || b instanceof Date) {
    return a instanceof Date && b instanceof Date && a.getTime() === b.getTime();
  }
  if (a && b && typeof a === 'object' && typeof b === 'object') {
    const ka = Object.keys(a), kb = Object.keys(b);
    return ka.length === kb.length && ka.every(k => Object.prototype.hasOwnProperty.call(b, k) && deepEq(a[k], b[k]));
  }
  return false;
}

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
  try { return inspect(x.v, { depth: 8 }); } catch { return String(x.v); }
}
function check(name, args) {
  const a = outcome((...x) => orig[name](...x), ...args);
  const b = outcome((...x) => rust[name](...x), ...args);
  const norm = m => m.replace(/[\uD800-\uDFFF]/g, '�');
  const same = (a.e || b.e)
    ? (a.e && b.e && a.e.constructor === b.e.constructor && norm(a.e.message) === norm(b.e.message))
    : deepEq(a.v, b.v);
  if (same) { pass++; return; }
  fail++;
  if (fails.length < 40) fails.push({ name, args: inspect(args, { depth: 6 }), a: show(a), b: show(b) });
}

const U8 = a => new Uint8Array(a);

// ---------- encodeVarint ----------
for (const v of [0, 1, 5, 127, 128, 129, 300, 16384, 2 ** 21 - 1, 2 ** 21, 2 ** 28, 2 ** 31 - 1, 2 ** 31, 2 ** 32 - 1, 2 ** 32, 2 ** 40, -1, -128, 1.5, 127.9, NaN, Infinity, -Infinity, '5', 'abc', '', null, undefined, true, [300], [1, 2], []]) {
  check('encodeVarint', [v]);
}

// ---------- encodeField ----------
for (const [fn, wt, val] of [
  [1, 0, 300], [1, 0, -1], [2, 0, 'x'], [1, 2, 'hello'], [1, 2, U8([1, 2, 3])], [1, 2, Buffer.from('buf')],
  [1, 2, 5], [1, 2, null], [1, 2, [1, 2]], [1, 2, { a: 1 }], [3, 1, 1.5], [3, 1, 'x'], [3, 5, 7], [3, 5, U8([9])],
  [300, 0, 1], [1.9, 0, 1], ['2', 0, 1], [1, '0', 5], [1, 7, 'x'], [-1, 0, 1],
]) {
  check('encodeField', [fn, wt, val]);
}

// ---------- decodeVarint / decodeField / decodeMessage ----------
const dvInputs = [
  [U8([0xAC, 0x02]), 0], [U8([0xFF, 0xFF, 0xFF, 0xFF, 0x0F]), 0], [U8([0x80]), 0],
  [U8([]), 0], [U8([1, 2, 3]), 1], [U8([1, 2, 3]), 5], [U8([1, 2, 3]), -1],
  [U8([1, 2, 3]), 1.5], [U8([1, 2, 3]), 'x'], [U8([0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01]), 0],
  [Buffer.from([10, 20]), 0], [[5, 130, 1], 0],
];
for (const a of dvInputs) check('decodeVarint', a);
const dfInputs = [
  [U8([0x08, 0x96, 0x01]), 0], [U8([0x0A, 0x03, 0x61, 0x62, 0x63]), 0],
  [U8([0x09, 1, 2, 3, 4, 5, 6, 7, 8]), 0], [U8([0x0D, 1, 2, 3, 4]), 0],
  [U8([0x0B, 1, 2, 3, 4, 5, 6, 7, 8]), 0], [U8([0x0F, 1, 2, 3, 4]), 0],
  [U8([0x1A, 0x02, 0x08, 0x01]), 0], [U8([]), 0], [U8([1]), 0], [U8([1, 2, 3]), 3],
  [U8([0x0A, 0x05, 0x01]), 0], [U8([0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x01]), 0],
  [U8([0x0A, 0x00]), 0], [U8([0x08]), 0],
];
for (const a of dfInputs) check('decodeField', a);
const dmInputs = [
  [U8([0x08, 0x96, 0x01, 0x0A, 0x03, 0x61, 0x62, 0x63])],
  [U8([0x0A, 0x02, 0x08, 0x01, 0x0A, 0x02, 0x08, 0x02])],
  [U8([0x08, 0x01, 0x08, 0x02, 0x08, 0x03])],
  [U8([0x0B, 1, 2, 3, 4, 5, 6, 7, 8, 0x0D, 1, 2, 3, 4])],
  [U8([0x0F, 1, 2, 3, 4])],
  [U8([])], [U8([0x08])], [U8([0xFF])],
  [Buffer.from([0x12, 0x03, 0x0a, 0x01, 0x78])],
  [[[8, 150, 1]]], ['abc'], [5], [null], [{}], [U8([0x0A, 0x02])],
];
for (const a of dmInputs) check('decodeMessage', a);

// ---------- encodeInstruction / encodeModel / encodeCursorSetting / encodeMessageId ----------
for (const t of ['hello', '', 0, null, undefined, 5, U8([1]), { toString: () => 'x' }]) check('encodeInstruction', [t]);
for (const m of ['gpt-4', '', null, 5, U8([65])]) check('encodeModel', [m]);
check('encodeCursorSetting', []);
for (const [id, role, sum] of [['m1', 1, null], ['m1', 2, 's1'], ['', 0, ''], [5, 'x', null], [null, undefined, 0]]) {
  check('encodeMessageId', [id, role, sum]);
}

// ---------- encodeMessage ----------
const tr1 = { tool_name: 'Write', tool_call_id: 'call_1', raw_args: '{"a":1}', result_content: 'done' };
const tr2 = { name: 'mcp__srv__tool', tool_call_id: 'x\nmc_model1', result: 'res', index: 2 };
const tr3 = { tool_name: 'mcp_custom_Read', tool_call_id: 'c2\nmc_m', result_content: 'r', tool_index: 0 };
for (const args of [
  ['hi', 1, 'id1'],
  ['hi', 1, 'id1', null, false, false, [], null],
  ['hi', 2, 'id2', null, true, true, [tr1], 'bubble'],
  ['hi', 2, 'id2', null, true, true, [tr1, tr2, tr3], null],
  ['content', 1, 'id', 7, true, false, 'notarray', 'sb'],
  ['c', 1, 'i', null, true, true, { length: 1 }, null],
  [U8([104, 105]), 1, U8([105, 100]), null, 1, 1, [], 1],
  ['', 0, '', null, false, false, [], ''],
  ['x', 1, 'y', null, true, true, [null], null],
  ['x', 1, 'y', null, true, true, [5], null],
  ['x', 1, 'y', null, true, true, 'abc', null],
]) {
  check('encodeMessage', args);
}

// ---------- encodeToolResult / buildToolResultRequest ----------
const toolResults = [
  tr1, tr2, tr3,
  { tool_name: 'mcp__a__b__c', tool_call_id: 'id\nmc_m\nextra', raw_args: '', result_content: '' },
  { tool_name: '', tool_call_id: '', result_content: '' },
  { tool_name: 5, name: 'fallback', tool_call_id: 'c', result_content: 'r' },
  { tool_name: 'plain', tool_call_id: 'only', result_content: 'x', tool_index: -3 },
  { tool_name: 'mcp_srv_tool', tool_call_id: 'c\nmc_', result_content: 'r' },
  { tool_name: 'mcp_', tool_call_id: 'c', result_content: 'r' },
  { tool_name: 'mcp__', tool_call_id: 'c', result_content: 'r' },
  { tool_name: 'mcp_custom_', tool_call_id: 'c', result_content: 'r' },
  null, undefined, 5, 'str', {},
];
for (const tr of toolResults) {
  check('encodeToolResult', [tr]);
  check('buildToolResultRequest', [tr]);
}

// ---------- encodeMcpTool / encodeMcpToolDefinition / encodeMcpTools ----------
const tools = [
  { function: { name: 'fn', description: 'd', parameters: { type: 'object', properties: { a: { type: 'string' } } } } },
  { name: 'top', description: 'td', input_schema: { x: 1 } },
  { name: 'top2', parameters: { should: 'skip' }, input_schema: { keep: true } },
  { function: { name: 'f2' }, name: 'ignored?' },
  { function: null, name: 'nn', inputSchema: { camel: 1 }, input_schema: { snake: 2 } },
  {}, null, undefined, 5, 'str', [], { function: { name: '', description: '', parameters: {} } },
];
for (const t of tools) {
  check('encodeMcpTool', [t]);
  check('encodeMcpToolDefinition', [t]);
}
for (const ts of [[], [tools[0], tools[1]], null, undefined, {}, 'ab', [null], [5], { length: 2 }]) {
  check('encodeMcpTools', [ts]);
}

// ---------- encodeAgentValue / decodeAgentValue ----------
const agentVals = [
  null, undefined, true, false, 0, 1.5, -3, NaN, Infinity, 'str', '', 'ünïcodé',
  [], [1, 'a', null, [true]], {}, { a: 1 }, { a: { b: [1, 2] }, '2': 'idx', '10': 'idx2', '1': 'one' },
  { nested: { deep: { deeper: [null, { x: 'y' }] } } },
  new Map([['k', 'v']]), new Set([1]), new Date(0), 10n, U8([1, 2]), Buffer.from('bb'),
  { '': 'emptykey', 'a b': 'space' },
];
for (const v of agentVals) {
  check('encodeAgentValue', [v]);
  // roundtrip through orig-encoded bytes for decode coverage
  const enc = outcome((x) => orig.encodeAgentValue(x), v);
  if (enc.v) check('decodeAgentValue', [enc.v]);
}
// hand-crafted agent values
for (const bytes of [
  U8([8, 1]), U8([16, 0, 0, 0, 0, 0, 0, 0, 0]), U8([26, 3, 97, 98, 99]),
  U8([32, 1]), U8([42, 0]), U8([50, 0]), U8([0x0A]), U8([]), U8([8]),
  U8([42, 4, 10, 0]), U8([0x32, 0x02, 0x0A, 0x00]),
]) {
  check('decodeAgentValue', [bytes]);
  check('decodeMcpArgs', [bytes]);
}

// ---------- decodeMcpArgs ----------
// Build args-map bytes via orig encodeAgentValue pieces is hard; craft via encodeField chain using orig helpers.
// Instead: feed outputs of encodeMcpTool* and random byte soups.
for (const bytes of [
  U8([]), U8([0x12, 0x00]), U8([0x12, 0x04, 0x0A, 0x01, 0x6B, 0x12, 0x00]),
  U8([0x0A, 0x03, 0x61, 0x62, 0x63, 0x18, 0x05, 0x22, 0x02, 0x78, 0x79]),
  U8([0x0A, 0x00, 0x18, 0x00, 0x22, 0x00]), U8([0x12, 0x06, 0x0A, 0x01, 0x61, 0x12, 0x01, 0x31]),
  'str', 5, null,
]) {
  check('decodeMcpArgs', [bytes]);
}

// ---------- encodeMcpResult* ----------
for (const arg of [
  undefined, {}, { textItems: ['a', 'b'] }, { imageItems: [{ data: U8([1, 2]), mimeType: 'image/png' }] },
  { textItems: [5, null, ''], imageItems: ['rawstring', { data: 'b64data' }], isError: true },
  { textItems: 'notarray' }, { imageItems: null }, null, 5,
]) {
  check('encodeMcpResultSuccess', [arg]);
}
for (const m of ['err', '', 0, null, undefined, {}, ['a'], 5n]) check('encodeMcpResultError', [m]);
for (const n of ['tool', '', 0, null, undefined, {}, 5]) check('encodeMcpResultToolNotFound', [n]);

// ---------- extractTextFromResponse ----------
// Build payloads with the ORIG encoder so both sides see identical bytes.
const respPayloads = [];
// simple text response: field 2 (RESPONSE) LEN → nested field 1 (RESPONSE_TEXT) LEN "hello"
respPayloads.push(U8([0x12, 0x07, 0x0A, 0x05, 0x68, 0x65, 0x6C, 0x6C, 0x6F]));
// thinking: field 2 → field 25 LEN → field 1 LEN "think"
respPayloads.push(U8([0x12, 0x0B, 0xC8, 0x01, 0x05, 0x0A, 0x03, 0x74, 0x68, 0x69, 0x6E, 0x6B]));
// both text+thinking
respPayloads.push(U8([0x12, 0x12, 0x0A, 0x05, 0x68, 0x65, 0x6C, 0x6C, 0x6F, 0xC8, 0x01, 0x03, 0x0A, 0x01, 0x21]));
// tool call: field 1 LEN → nested fields 3 (id), 9 (name), 11 (isLast), 10 (rawArgs)
respPayloads.push(U8([0x0A, 0x0F, 0x1A, 0x03, 0x69, 0x64, 0x31, 0x4A, 0x04, 0x6E, 0x61, 0x6D, 0x65, 0x58, 0x01]));
// tool call with multi-line id
respPayloads.push(U8([0x0A, 0x11, 0x1A, 0x07, 0x66, 0x69, 0x72, 0x73, 0x74, 0x0A, 0x32, 0x4A, 0x04, 0x74, 0x6F, 0x6F, 0x6C]));
// garbage / truncated / empty
respPayloads.push(U8([]), U8([0xFF]), U8([0x12, 0x05, 0x0A]), U8([0x0B, 1, 2, 3, 4, 5, 6, 7, 8]),
  U8([0x0A, 0x03, 0x0A, 0x01, 0x78]), U8([0x08, 0x01]), U8([0x12, 0x00]));
// field 1 with VARINT wire (value=number → TextDecoder throws → decodeError)
respPayloads.push(U8([0x08, 0x2A]));
// field 2 with VARINT wire
respPayloads.push(U8([0x10, 0x2A]));
// nested response with text field as VARINT → decode throws
respPayloads.push(U8([0x12, 0x02, 0x08, 0x2A]));
// MCP params nested: field1 → field27 LEN → field1 LEN → fields 1(name),3(params)
respPayloads.push(U8([
  0x0A, 0x10, 0x1A, 0x03, 0x69, 0x64, 0x31, 0x4A, 0x04, 0x6E, 0x61, 0x6D, 0x65,
  0xD8, 0x01, 0x04, 0x0A, 0x02, 0x1A, 0x00,
]));
for (const p of respPayloads) check('extractTextFromResponse', [p]);
// non-bytes payloads
for (const p of ['str', 5, null, {}, [1, 2, 3], U8([0x12, 0x07, 0x0A, 0x05, 0x68, 0x65, 0x6C, 0x6C, 0x6F])]) {
  check('extractTextFromResponse', [p]);
}

console.log(`\n${pass} pass, ${fail} fail`);
for (const f of fails) {
  console.log('---', f.name, f.args);
  console.log('  orig:', f.a);
  console.log('  rust:', f.b);
}
process.exit(fail ? 1 : 0);
