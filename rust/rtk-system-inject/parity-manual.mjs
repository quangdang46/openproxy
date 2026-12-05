// Manual parity: original injectSystemPrompt (git HEAD~ version saved as
// .sysinj-orig.mjs next to the adapter during verification) vs the Rust-backed
// adapter. The recorded diff only covers the `undefined` return; mutation
// parity is proven here. Run from js/9router/:
//   node ../../rust/rtk-system-inject/parity-manual.mjs
// Requires .sysinj-orig.mjs — regenerate with:
//   git show HEAD~1:js/9router/open-sse/rtk/systemInject.js > open-sse/rtk/.sysinj-orig.mjs
// (adjust the rev to the commit before the adapter landed)

import { injectSystemPrompt as orig } from "../../js/9router/open-sse/rtk/.sysinj-orig.mjs";
import { injectSystemPrompt as ported } from "../../js/9router/open-sse/rtk/systemInject.js";

const P = "BE\n\nBRIEF";
const FMTS = [
  "openai", "claude", "gemini", "gemini-cli", "vertex", "antigravity",
  "kiro", "responses", "unknown", undefined, null, 5,
];
const bodies = [
  { messages: [{ role: "user", content: "hi" }] },
  { messages: [{ role: "system", content: "old" }] },
  { messages: [{ role: "system", content: ["a"] }] },
  { messages: [{ role: "system", content: [{ type: "text", text: "x" }] }] },
  { messages: [{ role: "developer", content: "d" }] },
  { messages: [{ role: "user", content: "u" }, { role: "system", content: "s" }] },
  { messages: [] },
  { instructions: "inst" },
  { instructions: "" },
  { input: [{ type: "message", role: "system", content: [{ type: "input_text", text: "x" }] }] },
  { input: [{ type: "message", role: "user", content: "u" }] },
  { input: [] },
  { input: "string-input" },
  { system: "sysstr" },
  { system: "" },
  { system: [{ type: "text", text: "a" }, { type: "text", text: "b", cache_control: { type: "ephemeral" } }] },
  { system: [{ type: "text", text: "a" }] },
  { system: [{ type: "text", text: "BE BRIEF" }] },
  { system: null },
  { system: 5 },
  { system: { parts: [] } },
  { contents: [{ role: "user", parts: [] }] },
  { systemInstruction: { parts: [{ text: "old" }] } },
  { system_instruction: { parts: [] } },
  { request: { systemInstruction: { parts: [{ text: "r" }] } } },
  { request: { system_instruction: { parts: [{ text: "r" }] } } },
  { request: null, systemInstruction: { parts: [{ text: "x" }] } },
  { request: "str", systemInstruction: { parts: [{ text: "x" }] } },
  { request: [] },
  { conversationState: { history: [{ userInputMessage: { content: "u1" }, assistantResponseMessage: { content: "a" } }, { userInputMessage: { content: "u2" } }], currentMessage: { userInputMessage: { content: "cur" } } } },
  { conversationState: { history: [{ assistantResponseMessage: { content: "a" } }], currentMessage: { userInputMessage: { content: "cur" } } } },
  { conversationState: { history: [], currentMessage: { userInputMessage: { content: "cur" } } } },
  { conversationState: { history: [{ userInputMessage: { content: "BE BRIEF" } }] } },
  { conversationState: { currentMessage: { userInputMessage: { content: "" } } } },
  { conversationState: { currentMessage: {} } },
  { conversationState: { history: "notarray" } },
  { conversationState: null },
  {}, null, undefined, "str", 5, [], [{ x: 1 }],
  { messages: "notarray", input: [1] },
  { instructions: 5, messages: [{ role: "system", content: "s" }] },
  { system: [], systemInstruction: { parts: [{ text: "x" }] } },
];
const prompts = [P, "", null, undefined, 0, "a\n\nb", "x" + P, P + "tail", "BE\n\nBRIEF"];
const canon = (v) => JSON.stringify(v, (k, x) => (x === undefined ? { $u: 1 } : x));

let pass = 0, fail = 0;
const fails = [];
for (const b of bodies) {
  for (const f of FMTS) {
    for (const p of prompts) {
      for (const freeze of [false, true]) {
        const b1 = b === undefined ? undefined : structuredClone(b);
        const b2 = b === undefined ? undefined : structuredClone(b);
        if (freeze && b1 && typeof b1 === "object") {
          Object.freeze(b1);
          if (Array.isArray(b1.messages)) Object.freeze(b1.messages);
          if (Array.isArray(b1.system)) Object.freeze(b1.system);
        }
        if (freeze && b2 && typeof b2 === "object") {
          Object.freeze(b2);
          if (Array.isArray(b2.messages)) Object.freeze(b2.messages);
          if (Array.isArray(b2.system)) Object.freeze(b2.system);
        }
        try { orig(b1, f, p); } catch (_) {}
        try { ported(b2, f, p); } catch (_) {}
        if (canon(b1) === canon(b2)) pass++;
        else {
          fail++;
          if (fails.length < 10)
            fails.push({ b, f, p, freeze, orig: canon(b1)?.slice(0, 200), port: canon(b2)?.slice(0, 200) });
        }
      }
    }
  }
}
console.log(`${pass}/${pass + fail} parity`);
for (const f of fails) console.log("FAIL", JSON.stringify(f));
process.exit(fail ? 1 : 0);
