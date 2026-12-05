// Loads the native module built by `rust-anything build`.
const native = require('./concerns_rs.node')

// Structured values cross as JSON text. JSON has no `undefined`, NaN, -0, bigint, Date, Map, Set
// or bytes, and Rust strings no lone surrogates: those travel as one-key marker objects
// (`{"$undefined": true}`, `{"$num": "NaN"}`, `{"$map": [[k, v]]}`, `{"$bytes": [...]}`, ...),
// the same markers recordings use.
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
      : Object.fromEntries(Object.entries(v).map(([k, x]) => [k, revive(x)])))
    : v
// Most results carry no marker: skip the walk unless the text has one.
const decode = text => {
  const value = JSON.parse(text)
  return text.includes('"$') ? revive(value) : value
}
const fromUnits = (units) => {
  let out = ''
  for (let i = 0; i < units.length; i += 8192)
    out += String.fromCharCode.apply(null, Array.prototype.slice.call(units, i, i + 8192))
  return out
}

module.exports = { ...native }
const specs = {
  toOpenAIFinish: [[1, 1], 'json', false],
  fromOpenAIFinish: [[1, 1], 'json', false],
  encodeDataUri: [[1, 1], 'json', false],
  parseDataUri: [[1], 'json', false],
  safeParseJSON: [[1, 1], 'json', false],
  reasoningDelta: [[1, 0], 'json', false],
  liftReasoningAliases: [[1], 'json', false],
  extractReasoningText: [[1], 'json', false],
  effortToBudget: [[1], 'json', false],
  effortToThinkingLevel: [[1], 'json', false],
  budgetToLevel: [[1], 'json', false],
  budgetToEffort: [[1], 'json', false],
  stripThinkingSuffix: [[1], 'json', false],
  parseSuffix: [[1], 'json', false],
  extractThinking: [[1], 'json', false],
  captureThinking: [[1], 'json', false],
  generateToolCallId: [[0, 0, 0], 'json', false],
  getToolCallIds: [[1], 'json', false],
  hasToolResults: [[1, 1], 'json', false],
  defaultClaudeToolType: [[1], 'json', false],
  shouldDefaultClaudeToolType: [[1, 1, 1, 1], 'json', false],
  buildUsage: [[1], 'json', false],
  toOpenAIUsage: [[1, 1], 'json', false],
  collapseTextParts: [[1, 1], 'json', false],
  kiroEmptyUserContent: [[1], 'json', false],
  normalizeKiroToolSpecs: [[1], 'json', false],
  validateKiroConversation: [[1, 1, 1], 'json', false],
  canonicalizeKiroConversation: [[1], 'json', false],
  openAICompletionToClaudeMessage: [[1], 'json', false],
  fallbackToolCallId: [[1], 'json', false],
  ensureToolCallIds: [[1], 'json', false],
  ensureToolCallIdsEdits: [[1], 'json', false],
  fixMissingToolResponses: [[1], 'json', false],
  fixMissingToolResponsesEdits: [[1], 'json', false],
  stripUnsupportedModalities: [[1, 1, 1], 'json', false],
  stripUnsupportedModalitiesEdits: [[1, 1, 1], 'json', false],
  stripUnsupportedParams: [[1, 1, 1], 'json', false],
  stripUnsupportedParamsEdits: [[1, 1, 1, 1], 'json', false],
  applyThinking: [[1, 1, 1, 1, 1, 1], 'json', false],
  applyThinkingEdits: [[1, 1, 1, 1, 1, 1], 'json', false],
}
const classes = {

}
const convert = result => result === 'json' ? decode : result === 'units' ? fromUnits : x => x
// An omitted structured argument is `undefined`, not a missing value.
const prepare = (a, structured) => Array.from({ length: Math.max(a.length, structured.length) }, (_, i) => structured[i] ? encode(a[i]) : a[i])
// Functions: [structured arguments, result kind, async].
for (const [name, [structured, result, isAsync]] of Object.entries(specs)) {
  const call = native[name]
  const out = convert(result)
  module.exports[name] = isAsync
    ? async (...a) => out(await call(...prepare(a, structured)))
    : (...a) => {
        try {
          return out(call(...prepare(a, structured)))
        } catch (e) {
          throw jsError(e)
        }
      }
}
// ---------------------------------------------------------------------------
// Hand-maintained fidelity wrappers (keep in sync with
// js/9router/open-sse/translator/concerns/{thinkingUnified,paramSupport,
// modality}.js — the JS sources compute capability deps in JS and replay the
// port's ordered edits onto the caller's body; N-API cannot mutate arguments,
// so these exports mirror that contract for callers and for the diff's
// args_after check). `jsError`/`JS_ERRORS` are defined at the bottom of this
// file; they are only referenced inside call-time closures.
// ---------------------------------------------------------------------------
{
  const rustDataError = text => {
    const m = JS_ERRORS.exec(text ?? '')
    if (m) return new globalThis[m[1]](m[2])
    return new Error(text)
  }
  // paramSupport.js / thinkingUnified.js replay: `{op:"delete"|"set", path,
  // value}` — `set` assigns `e.value` at the path.
  const replayValueEdits = (body, edits) => {
    for (const e of edits) {
      let o = body
      for (let k = 0; k < e.path.length - 1; k++) o = o[e.path[k]]
      const key = e.path[e.path.length - 1]
      if (e.op === 'delete') {
        delete o[key]
        continue
      }
      o[key] = e.value
    }
  }
  // modality.js replay: `set` edits carry `items`; a single-key `{"$ref": i}`
  // item resolves against the array being replaced.
  const replayItemEdits = (body, edits) => {
    for (const e of edits) {
      let o = body
      for (let k = 0; k < e.path.length - 1; k++) o = o[e.path[k]]
      const key = e.path[e.path.length - 1]
      if (e.op === 'delete') {
        delete o[key]
        continue
      }
      const old = o[key]
      o[key] = e.items.map(it =>
        it !== null && typeof it === 'object' && Object.keys(it).length === 1 && '$ref' in it
          ? old[it.$ref]
          : it
      )
    }
  }

  // thinkingUnified.js `applyThinking`: the JS wrapper resolves
  // caps/supportedLevels/transportFmt/providerFmt from the capability and
  // provider tables, then replays `applyThinkingEdits` onto `body`. A recorded
  // 6th `deps` arg is ignored by the JS original — deps are always computed
  // here from (provider, cleanModel) exactly like the wrapper.
  const providerCapabilities = require('../provider-capabilities/index.cjs')
  const thinkingLevels = require('../thinking-levels/index.cjs')
  let PROVIDERS_CACHE
  const providersTable = () => {
    if (PROVIDERS_CACHE === undefined) {
      PROVIDERS_CACHE = require('../../js/9router/open-sse/providers/index.js').PROVIDERS
    }
    return PROVIDERS_CACHE
  }
  const jsonApplyThinkingEdits = module.exports.applyThinkingEdits
  const jsonParseSuffix = module.exports.parseSuffix
  module.exports.applyThinking = function applyThinking (targetFormat, model, body, provider, intent) {
    if (!body || typeof body !== 'object') return body
    const prov = provider === undefined ? null : provider
    const { cleanModel } = jsonParseSuffix(model)
    const caps = providerCapabilities.getCapabilitiesForModel(prov, cleanModel)
    const supportedLevels = thinkingLevels.getThinkingLevels(prov, cleanModel)
    const providerRec = prov ? providersTable()[prov] : null
    const transportFmt =
      providerRec?.transports?.find(t => t.format === targetFormat)?.thinkingFormat ?? null
    const providerFmt = providerRec?.thinkingFormat ?? null
    const res = jsonApplyThinkingEdits(targetFormat, model, body, prov, intent ?? null, {
      caps,
      supportedLevels,
      transportFmt,
      providerFmt,
    })
    replayValueEdits(body, res.edits)
    return body
  }

  // modality.js `stripUnsupportedModalities`: `{result, edits}` or
  // `{edits, error}` — partial edits replay before the data-carried error.
  const jsonStripModalitiesEdits = module.exports.stripUnsupportedModalitiesEdits
  module.exports.stripUnsupportedModalities = function stripUnsupportedModalities (body, sourceFormat, caps) {
    const res = jsonStripModalitiesEdits(body, sourceFormat, caps)
    replayItemEdits(body, res.edits)
    if (res.error) throw rustDataError(res.error)
    return res.result
  }

  // paramSupport.js `stripUnsupportedParams`: the only capability read
  // (`getCapabilitiesForModel().maxOutput`) stays lazy under the same gate as
  // the JS source (volcengine-ark glm-5/kimi clamp), then edits replay.
  const jsonStripParamsEdits = module.exports.stripUnsupportedParamsEdits
  const modelMaxOutput = (provider, model) => {
    if (provider === 'volcengine-ark' && /glm-5|kimi/i.test(String(model))) {
      const v = providerCapabilities.getCapabilitiesForModel(provider, model).maxOutput
      return v === undefined ? null : v
    }
    return null
  }
  module.exports.stripUnsupportedParams = function stripUnsupportedParams (provider, model, body) {
    const res = jsonStripParamsEdits(provider, model, body, modelMaxOutput(provider, model))
    replayValueEdits(body, res.edits)
    return body
  }
}
// Classes: a JS class around the native one, converting arguments and results.
const INNER = Symbol('native')
for (const [name, [ctor, methods]] of Object.entries(classes)) {
  const Native = native[name]
  const Wrapped = { [name]: class { constructor(...a) { this[INNER] = new Native(...prepare(a, ctor)) } } }[name]
  for (const [method, [structured, result]] of Object.entries(methods)) {
    const out = convert(result)
    Wrapped.prototype[method] = function (...a) { return out(this[INNER][method](...prepare(a, structured))) }
  }
  module.exports[name] = Wrapped
}

// The binary wire (see rust-anything's `wire.rs`): arguments are written into `wIn`, results read
// from `wOut`; both are registered with the native module once.
let wIn = new Uint8Array(1 << 16), wOut = new Uint8Array(1 << 16)
const wLen = new Uint32Array(1)
let iv = new DataView(wIn.buffer), ov = new DataView(wOut.buffer), at = 0, p = 0
native.rustAnythingWireInit(wIn, wOut, wLen)
const regrow = () => native.rustAnythingWireInit(wIn, wOut, wLen)
// Runs a wire function; a result larger than `wOut` is fetched once `wOut` has grown.
const wireCall = fn => {
  wLen[0] = at
  const n = fn()
  if (Number.isNaN(n)) return false
  if (n === Infinity) {
    p = 0
    throw new Error(rStr())
  }
  if (n < 0) {
    wOut = new Uint8Array(Math.max(wOut.length * 2, -n))
    ov = new DataView(wOut.buffer)
    native.rustAnythingWireInit(wIn, wOut, wLen)
    native.rustAnythingWireFlush()
  }
  p = 0
  return true
}

const need = n => {
  if (at + n <= wIn.length) return
  const grown = new Uint8Array(Math.max(wIn.length * 2, at + n))
  grown.set(wIn)
  wIn = grown
  iv = new DataView(wIn.buffer)
  regrow()
}
const wU8 = v => { need(1); iv.setUint8(at++, v) }
const wU32 = v => { need(4); iv.setUint32(at, v, true); at += 4 }
const wF64 = v => { need(8); iv.setFloat64(at, v, true); at += 8 }
const wUnits = s => {
  need(4 + 2 * s.length)
  iv.setUint32(at, s.length, true)
  at += 4
  for (let i = 0; i < s.length; i++) { iv.setUint16(at, s.charCodeAt(i), true); at += 2 }
}
const wStr = s => { wU8(4); wUnits(s) }
const wDyn = v => {
  switch (typeof v) {
    case 'undefined': wU8(0); return true
    case 'boolean': wU8(v ? 3 : 2); return true
    case 'number': wU8(4); wF64(v); return true
    case 'string': wU8(5); wUnits(v); return true
    case 'object':
      if (v === null) { wU8(1); return true }
      if (Array.isArray(v)) {
        wU8(6); wU32(v.length)
        for (let i = 0; i < v.length; i++) if (!wDyn(v[i])) return false
        return true
      }
      if (Object.getPrototypeOf(v) !== Object.prototype && Object.getPrototypeOf(v) !== null) return false
      {
        const keys = Object.keys(v)
        wU8(7); wU32(keys.length)
        for (const k of keys) { wUnits(k); if (!wDyn(v[k])) return false }
        return true
      }
  }
  return false
}
const rU8 = () => ov.getUint8(p++)
const rU32 = () => { const v = ov.getUint32(p, true); p += 4; return v }
const rF64 = () => { const v = ov.getFloat64(p, true); p += 8; return v }
// ignoreBOM: a leading U+FEFF is part of the string, not a byte-order mark.
const utf16 = new TextDecoder('utf-16le', { ignoreBOM: true })
const rUnits = (wellFormed) => {
  const n = rU32()
  let s
  if (n > 24 && wellFormed) s = utf16.decode(wOut.subarray(p, p + 2 * n))
  else {
    s = ''
    for (let i = 0; i < n; i++) s += String.fromCharCode(ov.getUint16(p + 2 * i, true))
  }
  p += 2 * n
  return s
}
// Tag 1: a string from Rust (well-formed); 4: raw code units, lone surrogates included.
const rStr = () => rUnits(rU8() === 1)
const rDyn = () => {
  switch (rU8()) {
    case 0: return undefined
    case 1: return null
    case 2: return false
    case 3: return true
    case 4: return rF64()
    case 5: return rUnits(false)
    case 6: { const n = rU32(); const a = new Array(n); for (let i = 0; i < n; i++) a[i] = rDynV(); return a }
    case 7: { const n = rU32(); const o = {}; for (let i = 0; i < n; i++) { const k = rUnits(false); Object.defineProperty(o, k, { value: rDynV(), enumerable: true, writable: true, configurable: true }) } return o }
  }
}
// The binary wire cannot express undefined/NaN/-0/Map/Set/Date/bytes: Rust emits
// them as single-key marker objects (`{"$undefined": true}`, `{"$map": [[k,v]]}`, ...).
// Revive those markers on decode, same as the JSON path's `revive`.
const isMarker = v => v !== null && typeof v === 'object' && !Array.isArray(v)
  && Object.keys(v).length === 1 && Object.keys(v)[0].startsWith('$')
const rDynV = () => {
  const v = rDyn()
  return isMarker(v) ? revive(v) : v
}

// `toOpenAIFinish`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.toOpenAIFinish
const call = native.toOpenAIFinishWire
const encode = (a0, a1) => {
at = 0
if (!wDyn(a0)) return false
if (!wDyn(a1)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.toOpenAIFinish = function toOpenAIFinish (a0, a1) {
  try {
    if (arguments.length <= 2 && encode(a0, a1) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `fromOpenAIFinish`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.fromOpenAIFinish
const call = native.fromOpenAIFinishWire
const encode = (a0, a1) => {
at = 0
if (!wDyn(a0)) return false
if (!wDyn(a1)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.fromOpenAIFinish = function fromOpenAIFinish (a0, a1) {
  try {
    if (arguments.length <= 2 && encode(a0, a1) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `encodeDataUri`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.encodeDataUri
const call = native.encodeDataUriWire
const encode = (a0, a1) => {
at = 0
if (!wDyn(a0)) return false
if (!wDyn(a1)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.encodeDataUri = function encodeDataUri (a0, a1) {
  try {
    if (arguments.length <= 2 && encode(a0, a1) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `parseDataUri`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.parseDataUri
const call = native.parseDataUriWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.parseDataUri = function parseDataUri (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `safeParseJSON`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.safeParseJSON
const call = native.safeParseJSONWire
const encode = (a0, a1) => {
at = 0
if (!wDyn(a0)) return false
if (!wDyn(a1)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.safeParseJSON = function safeParseJSON (a0, a1) {
  try {
    if (arguments.length <= 2 && encode(a0, a1) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `reasoningDelta`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.reasoningDelta
const call = native.reasoningDeltaWire
const encode = (a0, a1) => {
at = 0
if (!wDyn(a0)) return false
if (a1 === undefined) {
wU8(0)
} else if (a1 === null) {
return false
wU8(2)
} else {
wU8(1)
if (typeof a1 !== 'boolean') return false
wU8(a1 ? 1 : 0)
}
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.reasoningDelta = function reasoningDelta (a0, a1) {
  try {
    if (arguments.length <= 2 && encode(a0, a1) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `liftReasoningAliases`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.liftReasoningAliases
const call = native.liftReasoningAliasesWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.liftReasoningAliases = function liftReasoningAliases (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `extractReasoningText`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.extractReasoningText
const call = native.extractReasoningTextWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.extractReasoningText = function extractReasoningText (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `effortToBudget`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.effortToBudget
const call = native.effortToBudgetWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.effortToBudget = function effortToBudget (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `effortToThinkingLevel`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.effortToThinkingLevel
const call = native.effortToThinkingLevelWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.effortToThinkingLevel = function effortToThinkingLevel (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `budgetToLevel`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.budgetToLevel
const call = native.budgetToLevelWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.budgetToLevel = function budgetToLevel (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `budgetToEffort`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.budgetToEffort
const call = native.budgetToEffortWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.budgetToEffort = function budgetToEffort (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `stripThinkingSuffix`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.stripThinkingSuffix
const call = native.stripThinkingSuffixWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.stripThinkingSuffix = function stripThinkingSuffix (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `parseSuffix`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.parseSuffix
const call = native.parseSuffixWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.parseSuffix = function parseSuffix (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `extractThinking`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.extractThinking
const call = native.extractThinkingWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.extractThinking = function extractThinking (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `captureThinking`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.captureThinking
const call = native.captureThinkingWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.captureThinking = function captureThinking (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `generateToolCallId`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.generateToolCallId
const call = native.generateToolCallIdWire
const encode = (a0, a1, a2) => {
at = 0
if (a0 === undefined) {
wU8(0)
} else if (a0 === null) {
return false
wU8(2)
} else {
wU8(1)
if (typeof a0 !== 'number') return false
wF64(a0)
}
if (a1 === undefined) {
wU8(0)
} else if (a1 === null) {
return false
wU8(2)
} else {
wU8(1)
if (typeof a1 !== 'number') return false
wF64(a1)
}
if (a2 === undefined) {
wU8(0)
} else if (a2 === null) {
return false
wU8(2)
} else {
wU8(1)
if (typeof a2 !== 'string') return false
wStr(a2)
}
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.generateToolCallId = function generateToolCallId (a0, a1, a2) {
  if (illFormed(a2)) throw new TypeError('argument 3 of generateToolCallId has a lone surrogate, which a Rust String cannot hold')
  try {
    if (arguments.length <= 3 && encode(a0, a1, a2) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `getToolCallIds`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.getToolCallIds
const call = native.getToolCallIdsWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.getToolCallIds = function getToolCallIds (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `hasToolResults`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.hasToolResults
const call = native.hasToolResultsWire
const encode = (a0, a1) => {
at = 0
if (!wDyn(a0)) return false
if (!wDyn(a1)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.hasToolResults = function hasToolResults (a0, a1) {
  try {
    if (arguments.length <= 2 && encode(a0, a1) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `defaultClaudeToolType`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.defaultClaudeToolType
const call = native.defaultClaudeToolTypeWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.defaultClaudeToolType = function defaultClaudeToolType (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `shouldDefaultClaudeToolType`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.shouldDefaultClaudeToolType
const call = native.shouldDefaultClaudeToolTypeWire
const encode = (a0, a1, a2, a3) => {
at = 0
if (!wDyn(a0)) return false
if (!wDyn(a1)) return false
if (!wDyn(a2)) return false
if (!wDyn(a3)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.shouldDefaultClaudeToolType = function shouldDefaultClaudeToolType (a0, a1, a2, a3) {
  try {
    if (arguments.length <= 4 && encode(a0, a1, a2, a3) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `buildUsage`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.buildUsage
const call = native.buildUsageWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.buildUsage = function buildUsage (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `toOpenAIUsage`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.toOpenAIUsage
const call = native.toOpenAIUsageWire
const encode = (a0, a1) => {
at = 0
if (!wDyn(a0)) return false
if (!wDyn(a1)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.toOpenAIUsage = function toOpenAIUsage (a0, a1) {
  try {
    if (arguments.length <= 2 && encode(a0, a1) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `collapseTextParts`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.collapseTextParts
const call = native.collapseTextPartsWire
const encode = (a0, a1) => {
at = 0
if (!wDyn(a0)) return false
if (!wDyn(a1)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.collapseTextParts = function collapseTextParts (a0, a1) {
  try {
    if (arguments.length <= 2 && encode(a0, a1) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `kiroEmptyUserContent`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.kiroEmptyUserContent
const call = native.kiroEmptyUserContentWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.kiroEmptyUserContent = function kiroEmptyUserContent (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `normalizeKiroToolSpecs`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.normalizeKiroToolSpecs
const call = native.normalizeKiroToolSpecsWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.normalizeKiroToolSpecs = function normalizeKiroToolSpecs (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `validateKiroConversation`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.validateKiroConversation
const call = native.validateKiroConversationWire
const encode = (a0, a1, a2) => {
at = 0
if (!wDyn(a0)) return false
if (!wDyn(a1)) return false
if (!wDyn(a2)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.validateKiroConversation = function validateKiroConversation (a0, a1, a2) {
  try {
    if (arguments.length <= 3 && encode(a0, a1, a2) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}

// `canonicalizeKiroConversation`: binary wire; the JSON version handles inputs of other shapes.
{
const json = module.exports.canonicalizeKiroConversation
const call = native.canonicalizeKiroConversationWire
const encode = (a0) => {
at = 0
if (!wDyn(a0)) return false
return true
}
const decode = () => {
let t
t = rDynV()
return t
}
module.exports.canonicalizeKiroConversation = function canonicalizeKiroConversation (a0) {
  try {
    if (arguments.length <= 1 && encode(a0) && wireCall(call)) return decode()
    return json(...arguments)
  } catch (e) {
    throw jsError(e)
  }
}
}
const guards = {

}
const JS_ERRORS = /^(TypeError|RangeError|SyntaxError|ReferenceError|URIError|EvalError): ([\s\S]*)$/
const jsError = e => {
  const message = typeof e?.message === 'string' ? e.message : ''
  const typed = JS_ERRORS.exec(message)
  if (typed) return new globalThis[typed[1]](typed[2])
  if (/Expected$/.test(e?.code)) return Object.assign(new TypeError(message), { code: e.code })
  if (message.startsWith('Rust panic:')) e.code = 'RUST_PANIC'
  return e
}
const illFormed = v => typeof v === 'string' ? !v.isWellFormed() : Array.isArray(v) && v.some(illFormed)
for (const [name, [isAsync, strings]] of Object.entries(guards)) {
  const f = module.exports[name]
  if (typeof f !== 'function') continue
  const check = a => {
    for (const i of strings) {
      if (illFormed(a[i])) throw new TypeError(`argument ${i + 1} of ${name} has a lone surrogate, which a Rust String cannot hold`)
    }
  }
  module.exports[name] = isAsync
    ? { [name]: async function (...a) { check(a); try { return await f(...a) } catch (e) { throw jsError(e) } } }[name]
    : { [name]: function (...a) { check(a); try { return f(...a) } catch (e) { throw jsError(e) } } }[name]
}
