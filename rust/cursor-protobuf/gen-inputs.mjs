// Generates inputs.jsonl for rust-anything record — record-codec markers.
// All 22 ported exports are deterministic → all recorded.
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
const add = (fn, ...args) => lines.push(JSON.stringify({ fn, args: args.map(enc) }));

// ---- encodeVarint ----
for (const v of [0, 1, 5, 127, 128, 129, 300, 16384, 2 ** 21 - 1, 2 ** 21, 2 ** 28, 2 ** 31 - 1, 2 ** 31, 2 ** 32 - 1, 2 ** 32, 2 ** 40, -1, -128, 1.5, 127.9, NaN, Infinity, -Infinity, '5', 'abc', '', null, undefined, true, [300], [1, 2], []])
  add('encodeVarint', v);

// ---- encodeField ----
for (const wt of [0, 1, 2, 5, 3, '0', '2', null])
  for (const val of [0, 1, 300, 'x', 'hello', '', null, undefined, true, [1, 2], { a: 1 }, new Uint8Array([1, 2, 3]), Buffer.from([9, 8])])
    add('encodeField', 3, wt, val);
add('encodeField', -1, 0, 5);
add('encodeField', 1.5, 2, 'x');

// ---- encodeToolResult ----
const toolResults = [
  { tool_name: 'Write', tool_call_id: 'c1', result_content: 'done' },
  { tool_name: 'mcp__srv__tool', tool_call_id: 'id\nmc_m', raw_args: '{"a":1}', result: 'r', tool_index: 0, index: 1 },
  { tool_name: 'mcp_custom_Read', tool_call_id: 'x\nmc_', result_content: '', result: '' },
  { tool_name: '', tool_call_id: '', result_content: 'res' },
  { tool_name: 'plain', tool_call_id: 'only' },
  { tool_name: 5, tool_call_id: null, result_content: 7 },
  {},
  null, 5, 'str',
];
for (const t of toolResults) { add('encodeToolResult', t); add('buildToolResultRequest', t); }

// ---- encodeMessage ----
for (const content of ['hi', '', 5, null, undefined])
  for (const role of ['user', 'assistant', 'system', ''])
    add('encodeMessage', content, role, 'mid', null, false, false, [], null);
add('encodeMessage', 'hi', 'user', 'mid', 2, true, true, [{ tool_name: 'Write', tool_call_id: 'c1', result_content: 'done' }], 'bubble');
add('encodeMessage', 'hi', 'user', 'mid', 'chatMode', false, true, [{}, null, 5], null);
add('encodeMessage', null, 'user');
add('encodeMessage');

// ---- encodeInstruction / encodeModel / encodeCursorSetting ----
for (const t of ['do x', '', 'line1\nline2', 5, null, undefined]) add('encodeInstruction', t);
for (const m of ['gpt-5', 'claude-x', '', 5, null, undefined, 'mcp_custom_Y']) add('encodeModel', m);
add('encodeCursorSetting');

// ---- encodeMessageId ----
for (const [id, role, sum] of [['m1', 'user', null], ['m2', 'assistant', 's1'], [5, 'user', null], [null, 'user'], ['m', ''], ['', 'user', '']])
  add('encodeMessageId', id, role, sum);
add('encodeMessageId', 'm', 'user');
add('encodeMessageId');

// ---- encodeMcpTool / encodeMcpToolDefinition / encodeMcpTools ----
const tools = [
  { function: { name: 'fn', description: 'd', parameters: { type: 'object' } } },
  { name: 'top', description: 'td', input_schema: { type: 'object' } },
  { function: { name: 'f2' }, name: 'nm', parameters: { a: 1 }, inputSchema: { b: 2 } },
  { function: null },
  { function: { name: '' } },
  {},
  null, 5, 'str',
];
for (const t of tools) { add('encodeMcpTool', t); add('encodeMcpToolDefinition', t); }
for (const ts of [[], [tools[0]], [tools[0], tools[1], tools[2]], [null], [tools[0], null, tools[1]], 'ab', {}, 5, null])
  add('encodeMcpTools', ts);
add('encodeMcpTools');

// ---- decodeVarint / decodeField / decodeMessage ----
const byteSoups = [
  new Uint8Array([]), new Uint8Array([0]), new Uint8Array([0x08]), new Uint8Array([0x08, 0x96, 0x01]),
  new Uint8Array([0x0a, 0x03, 0x61, 0x62, 0x63]), new Uint8Array([0xff, 0xff, 0xff, 0xff, 0x0f]),
  new Uint8Array([0x80]), new Uint8Array([0x80, 0x80, 0x80, 0x80, 0x80, 0x01]),
  Buffer.from([0x12, 0x02, 0x68, 0x69]), Buffer.from([0x1a, 0x02, 0x08, 0x01]),
  new Uint8Array([97, 98, 99]), new Uint8Array([0x0b]), new Uint8Array([0x0d]), new Uint8Array([0x0f]),
  [0x08, 0x96, 0x01], 'abc', 5, null, {}, { $bytes: [1, 2, 3] },
];
for (const b of byteSoups) {
  add('decodeVarint', b, 0);
  add('decodeVarint', b, 1);
  add('decodeVarint', b, -1);
  add('decodeVarint', b, 1.5);
  add('decodeField', b, 0);
  add('decodeField', b, 2);
  add('decodeMessage', b);
}
// round-trip: encode then decode
for (const v of [1, 300, 'hi']) {
  // can't compose in inputs.jsonl — covered by fuzz instead
}

// ---- extractTextFromResponse ----
for (const b of byteSoups) add('extractTextFromResponse', b);

// ---- encodeAgentValue / decodeAgentValue ----
const agentValues = [
  null, undefined, true, false, 0, 1, -1, 0.5, -2.5, NaN, Infinity, -Infinity, 1e10,
  '', 'a', 'hello', 'mcp_custom_Read', 'x\nmc_model', '\u00e9', '5', 5n,
  [], [1], [1, 2], {}, { a: 1 }, { a: null, b: [1, 'x', { c: true }] },
  { 0: 'zero', 1: 'one', a: 'ay', '10': 'ten', '2': 'two' },
  { nested: { deep: { deeper: [1, { x: 'y' }] } } },
];
for (const v of agentValues) { add('encodeAgentValue', v); }
// decodeAgentValue on orig-encoded bytes: use known-good encodings via fuzz; here use raw soups
for (const b of byteSoups) add('decodeAgentValue', b);

// ---- decodeMcpArgs ----
for (const b of byteSoups) add('decodeMcpArgs', b);

// ---- encodeMcpResult* ----
for (const o of [
  {}, { textItems: [] }, { textItems: ['a', 'b'] }, { textItems: ['a', '', 5, null] },
  { imageItems: [{ data: new Uint8Array([1, 2]), mimeType: 'image/png' }] },
  { imageItems: [{ data: Buffer.from([9]), mimeType: 'image/jpeg' }, 's', null] },
  { textItems: ['x'], imageItems: [], isError: true },
  { textItems: 'x' }, { imageItems: null }, null, 5, {},
]) add('encodeMcpResultSuccess', o);
for (const m of ['err', '', 5, null, undefined, 'line1\nline2']) add('encodeMcpResultError', m);
for (const n of ['tool', '', 5, null, undefined]) add('encodeMcpResultToolNotFound', n);

writeFileSync('inputs.jsonl', lines.join('\n') + '\n');
console.log(lines.length, 'cases');
