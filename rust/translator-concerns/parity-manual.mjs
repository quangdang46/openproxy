// Manual parity sweep for translator-concerns — recorded fuzz was thin on the
// Kiro conversation functions, so exercise realistic shapes directly.
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const rs = require('../../rust/translator-concerns/index.cjs');

const M = await import('../../js/9router/open-sse/translator/concerns/chunk.js');
const F = await import('../../js/9router/open-sse/translator/concerns/finishReason.js');
const I = await import('../../js/9router/open-sse/translator/concerns/image.js');
const JS = await import('../../js/9router/open-sse/translator/concerns/json.js');
const K = await import('../../js/9router/open-sse/translator/concerns/kiroConversation.js');
const MS = await import('../../js/9router/open-sse/translator/concerns/message.js');
const R = await import('../../js/9router/open-sse/translator/concerns/reasoning.js');
const T = await import('../../js/9router/open-sse/translator/concerns/thinking.js');
const TU = await import('../../js/9router/open-sse/translator/concerns/thinkingUnified.js');
const TC = await import('../../js/9router/open-sse/translator/concerns/toolCall.js');
const U = await import('../../js/9router/open-sse/translator/concerns/usage.js');

let pass = 0, fail = 0;
const fails = [];

function norm(v, seen = new Set()) {
  if (v === undefined) return {$u: 1};
  if (v === null || typeof v !== 'object') return v;
  if (seen.has(v)) return '[Circular]';
  seen.add(v);
  if (v instanceof Map) return {$map: [...v.entries()].map(([k, x]) => [norm(k), norm(x)])};
  if (v instanceof Set) return {$set: [...v].map(norm)};
  if (Array.isArray(v)) return v.map(x => norm(x, seen));
  const o = {};
  for (const k of Object.keys(v)) o[k] = norm(v[k], seen);
  return o;
}
function call(f, args) {
  try { return {ok: norm(f(...args))}; }
  catch (e) { return {err: e.constructor.name + ': ' + e.message}; }
}
function eq(name, jsFn, rsFn, ...args) {
  const j = call(jsFn, args);
  const r = call(rsFn, args);
  const normErr = s => s && s.err && s.err.replace(/\(intermediate value\)+/g, 'X');
  const same = JSON.stringify(j) === JSON.stringify(r) ||
    (normErr(j) && normErr(r) && normErr(j) === normErr(r));
  if (same) { pass++; }
  else { fail++; fails.push({name, args: JSON.stringify(args, (k,v)=>v instanceof Map?[...v.entries()]:v===undefined?'__undef__':v).slice(0,300), js: JSON.stringify(j).slice(0,500), rs: JSON.stringify(r).slice(0,500)}); }
}

// ---- finishReason ----
for (const fmt of ['claude', 'openai', 'commandcode', 'gemini', 'kiro', 'ollama', 'weird']) {
  for (const reason of ['end_turn', 'stop', 'length', 'max_tokens', 'tool_use', 'tool_calls', 'tool-calls', 'content_filter', 'refusal', 'STOP', 'MAX_TOKENS', 'SAFETY', 'error', '', 0, null, undefined, {}]) {
    eq(`toOpenAIFinish(${fmt},${String(reason)})`, F.toOpenAIFinish, rs.toOpenAIFinish, reason, fmt);
    eq(`fromOpenAIFinish(${fmt},${String(reason)})`, F.fromOpenAIFinish, rs.fromOpenAIFinish, reason, fmt);
  }
}

// ---- image/json ----
eq('encodeDataUri', I.encodeDataUri, rs.encodeDataUri, 'image/png', 'aGk=');
eq('encodeDataUri undef', I.encodeDataUri, rs.encodeDataUri, undefined, null);
eq('parseDataUri ok', I.parseDataUri, rs.parseDataUri, 'data:image/png;base64,aGk=');
eq('parseDataUri bad', I.parseDataUri, rs.parseDataUri, 'data:x;base64,');
eq('parseDataUri notdata', I.parseDataUri, rs.parseDataUri, 'http://x');
eq('parseDataUri null', I.parseDataUri, rs.parseDataUri, null);
eq('safeParseJSON ok', JS.safeParseJSON, rs.safeParseJSON, '{"a":1}', null);
eq('safeParseJSON bad', JS.safeParseJSON, rs.safeParseJSON, '{bad', {fb: 1});
eq('safeParseJSON num', JS.safeParseJSON, rs.safeParseJSON, '1e999', 'FB');
eq('safeParseJSON nonstr', JS.safeParseJSON, rs.safeParseJSON, 42, 'FB');

// ---- thinking.js ----
for (const e of ['low', 'MEDIUM', 'high', 'xhigh', 'max', 'none', 'off', 'weird', '', 0, null, undefined, {}]) {
  eq(`effortToBudget(${String(e)})`, T.effortToBudget, rs.effortToBudget, e);
  eq(`effortToThinkingLevel(${String(e)})`, T.effortToThinkingLevel, rs.effortToThinkingLevel, e);
}
for (const b of [0, 100, 768, 769, 4096, 4097, 16384, 16385, 28672, 28673, 80384, 80385, -5, '4096', null, undefined, NaN]) {
  eq(`budgetToLevel(${String(b)})`, T.budgetToLevel, rs.budgetToLevel, b);
  eq(`budgetToEffort(${String(b)})`, T.budgetToEffort, rs.budgetToEffort, b);
}

// ---- thinkingUnified ----
for (const m of ['gpt-5(high)', 'claude(xhigh)', 'model(none)', 'model(2048)', 'model(abc)', 'model()', 'model', '(high)', 'a(b(c))', '  spaced  ( low )  ', 'model(__proto__)', 'model(constructor)', 'model(toString)', 'model(hasOwnProperty)', 'model(valueOf)', 5, null]) {
  eq(`stripThinkingSuffix(${String(m)})`, TU.stripThinkingSuffix, rs.stripThinkingSuffix, m);
  eq(`parseSuffix(${String(m)})`, TU.parseSuffix, rs.parseSuffix, m);
}
const thinkingBodies = [
  {output_config: {effort: 'high'}},
  {reasoning_effort: 'low'},
  {reasoning: {effort: 'medium'}},
  {reasoning: 'summarized'},
  {thinking: {type: 'enabled', budget_tokens: 5000}},
  {thinking: {type: 'adaptive'}},
  {thinking: {type: 'disabled'}},
  {thinkingConfig: {thinkingLevel: 'HIGH'}},
  {generationConfig: {thinkingConfig: {thinkingBudget: -1}}},
  {request: {generationConfig: {thinkingConfig: {thinkingBudget: 0}}}},
  {enable_thinking: false},
  {enable_thinking: true, thinking_budget: 2048},
  {enable_thinking: true},
  // `||` truthy chain: falsy thinkingConfig must fall through to nested sources
  {thinkingConfig: null, generationConfig: {thinkingConfig: {thinkingLevel: 'low'}}},
  {thinkingConfig: 0, request: {generationConfig: {thinkingConfig: {thinkingBudget: 100}}}},
  {thinkingConfig: '', generationConfig: {thinkingConfig: {thinkingBudget: -5}}},
  {thinkingConfig: {thinkingLevel: 'low'}, generationConfig: {thinkingConfig: {thinkingLevel: 'high'}}},
  {thinkingConfig: {thinkingBudget: 'abc'}},
  {thinkingConfig: []},
  {}, null, 'x',
];
for (const b of thinkingBodies) {
  eq(`extractThinking(${JSON.stringify(b)})`, TU.extractThinking, rs.extractThinking, b);
  eq(`captureThinking(${JSON.stringify(b)})`, TU.captureThinking, rs.captureThinking, b);
}

// ---- reasoning ----
for (const d of [{reasoning_content: 'a'}, {reasoning: 'b'}, {reasoning_details: [{text: 'x'}, {content: 'y'}, 'z']}, {reasoning_content: '', reasoning: 'fallback'}, {}, null, 'str', 5]) {
  eq(`liftReasoningAliases(${JSON.stringify(d)})`, R.liftReasoningAliases, rs.liftReasoningAliases, d);
  eq(`extractReasoningText(${JSON.stringify(d)})`, R.extractReasoningText, rs.extractReasoningText, d);
  eq(`reasoningDelta t(${JSON.stringify(d)})`, R.reasoningDelta, rs.reasoningDelta, d, true);
  eq(`reasoningDelta f(${JSON.stringify(d)})`, R.reasoningDelta, rs.reasoningDelta, d, false);
}

// ---- toolCall ----
eq('genToolCallId', TC.generateToolCallId, rs.generateToolCallId, 3, 1, 'get_weather');
eq('genToolCallId badname', TC.generateToolCallId, rs.generateToolCallId, 0, 0, 'a b!c');
eq('genToolCallId none', TC.generateToolCallId, rs.generateToolCallId);
eq('getToolCallIds asst', TC.getToolCallIds, rs.getToolCallIds, {role: 'assistant', tool_calls: [{id: 'a'}, {id: ''}, {}, {id: 'b'}], content: [{type: 'tool_use', id: 'c'}, {type: 'text'}]});
eq('getToolCallIds user', TC.getToolCallIds, rs.getToolCallIds, {role: 'user', tool_calls: [{id: 'x'}]});
eq('getToolCallIds str', TC.getToolCallIds, rs.getToolCallIds, 'hi');
for (const [msg, ids] of [
  [{role: 'tool', tool_call_id: 'a'}, ['a', 'b']],
  [{role: 'tool', tool_call_id: 'z'}, ['a']],
  [{role: 'user', content: [{type: 'tool_result', tool_use_id: 'a'}]}, ['a']],
  [{role: 'user', content: 'plain'}, ['a']],
  [{role: 'assistant'}, ['a']],
  [null, ['a']],
  [{role: 'tool'}, 'abc'],
  [{role: 'tool', tool_call_id: 'b'}, 'abc'],
  // String.includes coerces needle via ToString ({} → "[object Object]")
  [{role: 'tool', tool_call_id: {}}, 'abc[object Object]x'],
  [{role: 'tool', tool_call_id: 5}, 'a5b'],
  // absent tool_use_id → JS passes undefined → "undefined" substring
  [{role: 'user', content: [{type: 'tool_result'}]}, 'xundefinedx'],
  [{role: 'user', content: [{type: 'tool_result', tool_use_id: undefined}]}, 'undefined'],
  [{role: 'user', content: [{type: 'tool_result', tool_use_id: 'a'}]}, 'undefined'],
  // null block throws on .type access
  [{role: 'user', content: [null, {type: 'tool_result', tool_use_id: 'a'}]}, ['a']],
  // non-array non-string ids: {length} truthy → .includes TypeError; else false
  [{}, {length: 2}],
  [{}, {length: 0}],
  [{}, 5],
  // null/undefined ids → .length TypeError
  [{}, null],
  [{}, undefined],
  // array ids with undefined element
  [{role: 'user', content: [{type: 'tool_result'}]}, [undefined]],
  [{role: 'tool', tool_call_id: 'a'}, ['a']],
]) {
  eq(`hasToolResults(${JSON.stringify(msg)},${JSON.stringify(ids)})`, TC.hasToolResults, rs.hasToolResults, msg, ids);
}
eq('defaultClaudeToolType', TC.defaultClaudeToolType, rs.defaultClaudeToolType, [{name: 'a'}, {type: 'builtin', name: 'b'}, 'str', 5, null]);
eq('shouldDefault', TC.shouldDefaultClaudeToolType, rs.shouldDefaultClaudeToolType, 'kiro', 'claude', [{type: 'x'}], {kiro: {quirks: {requireClaudeToolType: true}}, other: {}});
eq('shouldDefault false', TC.shouldDefaultClaudeToolType, rs.shouldDefaultClaudeToolType, 'x', 'openai', [{}], {});
eq('shouldDefault arr-provider', TC.shouldDefaultClaudeToolType, rs.shouldDefaultClaudeToolType, ['kiro'], 'claude', [{}], {kiro: {quirks: {requireClaudeToolType: true}}});

// ---- usage ----
eq('buildUsage full', U.buildUsage, rs.buildUsage, {promptTokens: 10, completionTokens: 5, totalTokens: 15, cachedTokens: 3, cacheCreationTokens: 2, reasoningTokens: 4});
eq('buildUsage partial', U.buildUsage, rs.buildUsage, {promptTokens: '10', completionTokens: null});
eq('buildUsage null', U.buildUsage, rs.buildUsage, null);
for (const [raw, kind] of [
  [{input_tokens: 10, output_tokens: 5, cache_read_input_tokens: 2, cache_creation_input_tokens: 1}, 'claude'],
  [{promptTokenCount: 10, candidatesTokenCount: 5, thoughtsTokenCount: 2, totalTokenCount: 17, cachedContentTokenCount: 3}, 'gemini'],
  [{promptTokenCount: 10, totalTokenCount: 20, thoughtsTokenCount: 2}, 'gemini'],
  [{inputTokens: 8, outputTokens: 4, cache_read_input_tokens: 1, cachedTokens: 2, cached_tokens: 3, cache_creation_input_tokens: 1}, 'kiro'],
  [{prompt_eval_count: 7, eval_count: 3, prompt_eval_cached_count: 1}, 'ollama'],
  [{inputTokens: 8, outputTokens: 4, totalTokens: 20, inputTokenDetails: {cacheReadTokens: 2, cacheWriteTokens: 1}}, 'commandcode'],
  [{inputTokens: 8, outputTokens: 4}, 'commandcode'],
  [{foo: 1}, 'unknown'],
  [{foo: 1}, 'toString'],
  [{foo: 1}, 'constructor'],
  [{foo: 1}, '__proto__'],
  [null, 'claude'],
  ['str', 'claude'],
  [5, 'gemini'],
]) {
  eq(`toOpenAIUsage(${JSON.stringify(raw)},${kind})`, U.toOpenAIUsage, rs.toOpenAIUsage, raw, kind);
}

// ---- message ----
eq('collapse basic', MS.collapseTextParts, rs.collapseTextParts, [{type: 'text', text: 'hi'}]);
eq('collapse multi', MS.collapseTextParts, rs.collapseTextParts, [{type: 'text', text: 'a'}, {type: 'text', text: 'b'}]);
eq('collapse cache', MS.collapseTextParts, rs.collapseTextParts, [{type: 'text', text: 'hi', cache_control: {type: 'ephemeral'}}], {preserveCacheControl: true});
eq('collapse str', MS.collapseTextParts, rs.collapseTextParts, 'ab');
eq('collapse null', MS.collapseTextParts, rs.collapseTextParts, null);

// ---- kiroConversation ----
eq('kiroEmpty true', K.kiroEmptyUserContent, rs.kiroEmptyUserContent, true);
eq('kiroEmpty false', K.kiroEmptyUserContent, rs.kiroEmptyUserContent, 0);

const toolspecs = [
  {type: 'function', function: {name: 'get_weather', description: 'Get weather', parameters: {type: 'object', properties: {city: {type: 'string'}}, required: ['city'], additionalProperties: false}}},
  {name: 'direct_tool', description: 'Direct', input_schema: {type: 'object'}},
  {function: {name: '  ', description: 'blank'}},
  {function: {name: 'a b!c@d', description: 'weird'}},
  {function: {name: 'get_weather'}},
  'junk', 5, null, [],
  {function: {name: 'x'.repeat(80), description: 'y'.repeat(20000)}},
];
eq('normalizeKiroToolSpecs', K.normalizeKiroToolSpecs, rs.normalizeKiroToolSpecs, toolspecs);
eq('normalizeKiroToolSpecs empty', K.normalizeKiroToolSpecs, rs.normalizeKiroToolSpecs, []);
eq('normalizeKiroToolSpecs nonarr', K.normalizeKiroToolSpecs, rs.normalizeKiroToolSpecs, {a: 1});

const historyValid = [
  {userInputMessage: {content: 'hi', modelId: 'm'}},
  {assistantResponseMessage: {content: 'hello', toolUses: [{toolUseId: 't1', name: 'get_weather', input: {city: 'HN'}}]}},
  {userInputMessage: {content: '', userInputMessageContext: {toolResults: [{toolUseId: 't1', status: 'success', content: [{text: 'sunny'}]}]}}},
];
const curMsg = {userInputMessage: {content: 'thanks?', modelId: 'm2'}};
const specList = [{toolSpecification: {name: 'get_weather', description: 'd', inputSchema: {json: {type: 'object'}}}}];

eq('canonicalize basic', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation,
  {history: historyValid, currentMessage: curMsg, modelId: 'm', toolSpecs: specList});
eq('canonicalize empty', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation, {});
eq('canonicalize null', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation, null);
eq('canonicalize noHistory', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation, {currentMessage: curMsg});
eq('canonicalize orphanResults', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation,
  {history: [{userInputMessage: {content: 'x', userInputMessageContext: {toolResults: [{toolUseId: 'zz', content: 'data'}]}}}], currentMessage: curMsg});
eq('canonicalize missingResult', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation,
  {history: [{userInputMessage: {content: 'hi'}}, {assistantResponseMessage: {content: '', toolUses: [{toolUseId: 't1', name: 'get_weather', input: {}}]}}], currentMessage: curMsg, toolSpecs: specList});
eq('canonicalize nameMap', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation,
  {history: historyValid, currentMessage: curMsg, nameMap: new Map([['raw_name', 'mapped_name']]), toolSpecs: [{toolSpecification: {name: 'mapped_name'}}]});
eq('canonicalize badSpecs', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation,
  {history: historyValid, currentMessage: curMsg, toolSpecs: 'nope'});
eq('canonicalize mergeUsers', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation,
  {history: [{userInputMessage: {content: 'a'}}, {userInputMessage: {content: 'b', images: ['i1']}}, {assistantResponseMessage: {content: 'c'}}], currentMessage: curMsg});
eq('canonicalize mergeAssist', K.canonicalizeKiroConversation, rs.canonicalizeKiroConversation,
  {history: [{userInputMessage: {content: 'a'}}, {assistantResponseMessage: {content: 'x', toolUses: [{toolUseId: 't', name: 'n', input: {}}]}}, {assistantResponseMessage: {content: 'y'}}], currentMessage: curMsg});

eq('validate valid', K.validateKiroConversation, rs.validateKiroConversation, historyValid, curMsg, specList);
eq('validate badRole', K.validateKiroConversation, rs.validateKiroConversation, [{assistantResponseMessage: {content: 'x'}}, curMsg], []);
eq('validate pair', K.validateKiroConversation, rs.validateKiroConversation,
  [{userInputMessage: {content: 'a'}}, {assistantResponseMessage: {content: '', toolUses: [{toolUseId: 't1', name: 'get_weather'}]}}, {userInputMessage: {content: 'b', userInputMessageContext: {toolResults: [{toolUseId: 'other'}]}}}, curMsg], []);
eq('validate dupId', K.validateKiroConversation, rs.validateKiroConversation,
  [{userInputMessage: {content: 'a'}}, {assistantResponseMessage: {content: '', toolUses: [{toolUseId: 't', name: 'n'}, {toolUseId: 't', name: 'n'}]}}, {userInputMessage: {content: 'b', userInputMessageContext: {toolResults: [{toolUseId: 't'}, {toolUseId: 't'}]}}}, curMsg], [{toolSpecification: {name: 'n'}}]);
eq('validate orphan0', K.validateKiroConversation, rs.validateKiroConversation,
  [{userInputMessage: {content: 'x', userInputMessageContext: {toolResults: [{toolUseId: 'z'}]}}}, curMsg], []);
eq('validate noCurrent', K.validateKiroConversation, rs.validateKiroConversation, [], {});
eq('validate nullSpecs', K.validateKiroConversation, rs.validateKiroConversation, [], curMsg, null);
eq('validate strHistory', K.validateKiroConversation, rs.validateKiroConversation, 'ab', curMsg, []);

// buildChunk is js_only (object-identity requirement) — not ported, no parity cases.

console.log(`\n${pass} pass, ${fail} fail`);
for (const f of fails.slice(0, 25)) {
  console.log('\nFAIL', f.name, f.args);
  console.log('  js:', f.js);
  console.log('  rs:', f.rs);
}
process.exit(fail ? 1 : 0);
