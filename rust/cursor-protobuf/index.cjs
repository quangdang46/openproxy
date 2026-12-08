// Loads the native module built by `cargo build --release` + copy DLL -> .node.
const native = require('./cursor_protobuf_rs.node')

// Structured values cross as JSON text with one-key marker objects for
// values JSON cannot express (same markers as other rust-anything crates).
const replacer = function (k, v) {
  const raw = this[k]
  if (raw instanceof Date) return { $date: Number.isNaN(raw.getTime()) ? 'Invalid' : raw.toISOString() }
  if (typeof Buffer !== 'undefined' && Buffer.isBuffer(raw)) return { $buffer: Array.from(raw) }
  if (raw instanceof Uint8Array) return { $bytes: Array.from(raw) }
  if (raw instanceof Map) return { $map: [...raw] }
  if (raw instanceof Set) return { $set: [...raw] }
  return v === undefined ? { $undefined: true }
    : typeof v === 'bigint' ? { $bigint: String(v) }
    : typeof v === 'number' ? (Number.isFinite(v) && !Object.is(v, -0) ? v : { $num: Object.is(v, -0) ? '-0' : String(v) })
    : typeof v === 'string' && !v.isWellFormed() ? { $utf16: Array.from({ length: v.length }, (_, i) => v.charCodeAt(i)) }
    : v
}
const encode = v => JSON.stringify(v, replacer)
const single = (v, key) => Object.keys(v).length === 1 && key in v
const fromUnits = units => {
  let out = ''
  for (let i = 0; i < units.length; i += 8192) {
    out += String.fromCharCode.apply(null, Array.prototype.slice.call(units, i, i + 8192))
  }
  return out
}
const revive = v => Array.isArray(v) ? v.map(revive)
  : v !== null && typeof v === 'object'
    ? (single(v, '$undefined') ? undefined
      : single(v, '$utf16') ? fromUnits(v.$utf16)
      : single(v, '$num') ? Number(v.$num)
      : single(v, '$bigint') ? BigInt(v.$bigint)
      : single(v, '$date') ? new Date(v.$date)
      : single(v, '$bytes') ? Uint8Array.from(v.$bytes)
      : single(v, '$buffer') ? Buffer.from(v.$buffer)
      : single(v, '$map') ? new Map(v.$map.map(([k, x]) => [revive(k), revive(x)]))
      : single(v, '$set') ? new Set(v.$set.map(revive))
      : single(v, '$utf16obj') ? Object.fromEntries(v.$utf16obj.map(([u, x]) => [fromUnits(single(u, '$utf16') ? u.$utf16 : u), revive(x)]))
      : single(v, '$aliasproto') ? (v.$aliasproto === '__proto__' ? Object.prototype : Object.prototype[v.$aliasproto])
      : Object.fromEntries(Object.entries(v).map(([k, x]) => [k, revive(x)])))
    : v
const decode = text => {
  const value = JSON.parse(text)
  return text.includes('"$') ? revive(value) : value
}
const restoreError = e => {
  if (e instanceof Error && typeof e.message === 'string') {
    for (const [prefix, Ctor] of [['TypeError: ', TypeError], ['RangeError: ', RangeError], ['URIError: ', URIError]]) {
      if (e.message.startsWith(prefix)) {
        const t = new Ctor(e.message.slice(prefix.length))
        t.stack = e.stack
        throw t
      }
    }
  }
  throw e
}

module.exports = { ...native }
const specs = {
  encodeVarint: [[0], 'json', false],
  encodeField: [[0, 1, 2], 'json', false],
  decodeVarint: [[0, 1], 'json', false],
  decodeField: [[0, 1], 'json', false],
  decodeMessage: [[0], 'json', false],
  encodeMessage: [[0, 1, 2, 3, 4, 5, 6, 7], 'json', false],
  encodeInstruction: [[0], 'json', false],
  encodeModel: [[0], 'json', false],
  encodeCursorSetting: [[], 'json', false],
  encodeMessageId: [[0, 1, 2], 'json', false],
  encodeMcpTool: [[0], 'json', false],
  encodeToolResult: [[0], 'json', false],
  buildToolResultRequest: [[0], 'json', false],
  extractTextFromResponse: [[0], 'json', false],
  encodeAgentValue: [[0], 'json', false],
  decodeAgentValue: [[0], 'json', false],
  encodeMcpToolDefinition: [[0], 'json', false],
  encodeMcpTools: [[0], 'json', false],
  decodeMcpArgs: [[0], 'json', false],
  encodeMcpResultSuccess: [[0], 'json', false],
  encodeMcpResultError: [[0], 'json', false],
  encodeMcpResultToolNotFound: [[0], 'json', false],
}
const convert = result => result === 'json' ? v => decode(v) : result === 'units' ? fromUnits : x => x
const prepare = (a, structured) =>
  Array.from({ length: Math.max(a.length, structured.length) }, (_, i) => structured.includes(i) ? encode(a[i]) : a[i])
for (const [name, [structured, result, isAsync]] of Object.entries(specs)) {
  const call = (...a) => {
    try {
      return native[name](...a)
    } catch (e) {
      restoreError(e)
    }
  }
  const out = convert(result)
  module.exports[name] = isAsync
    ? async (...a) => out(await call(...prepare(a, structured)))
    : (...a) => out(call(...prepare(a, structured)))
}
