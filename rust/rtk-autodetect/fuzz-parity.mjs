// Fuzz parity for autoDetectFilter — deterministic PRNG, 4000 cases.
// Run from rust/rtk-autodetect/: node fuzz-parity.mjs
import { autoDetectFilter as ported } from "../../js/9router/open-sse/rtk/autodetect.js";

const name = (f) => (f ? f.filterName || f.name || "anon" : null);
let seed = 0x9e3779b9;
const rnd = () => (seed = (seed * 1103515245 + 12345) >>> 0) / 0x100000000;
const pick = (a) => a[Math.floor(rnd() * a.length)];

const FRAGS = [
  "diff --git a/x b/x", "@@ -1 +1 @@", "commit abc1234", "commit ABCDEF1",
  "On branch main", "nothing to commit", "Changes not staged", "Changes to be committed",
  "Untracked files:", "npm warn x", "yarn error y", "Compiling foo",
  "Downloading bar", "added 5 packages", "[ERROR] z", "BUILD SUCCESS",
  "BUILD FAILED", "Finished dev", "Successfully installed q", "ERROR: w",
  "src/a.js:10:x", "./rel/path", "/abs/path", "C:\\win\\path",
  "├── node", "│   ├── sub", "└── end", "total 42",
  "-rw-r--r-- 1 u g 1 f", "drwxr-xr-x 1 u g 2 d", " M mod.js", "?? new.js",
  "Result of search in 's' (total 3 files):", "  12|numbered",
  "random text", "", " ", "\t", "", "emoji 😀 test",
  "x".repeat(50), "0".repeat(30),
];
const SEPS = ["\n", "\r\n", "\r", "\u2028", "\u2029", "\n\n"];

function genText() {
  const n = 1 + Math.floor(rnd() * 12);
  let t = "";
  for (let i = 0; i < n; i++) t += pick(FRAGS) + pick(SEPS);
  if (rnd() < 0.15) t = "x".repeat(900 + Math.floor(rnd() * 500)) + t; // >1024 window
  if (rnd() < 0.1) t += "y".repeat(300);
  return t;
}

let pass = 0, fail = 0;
const N = 4000;
for (let i = 0; i < N; i++) {
  const t = genText();
  let a, b, ea = null, eb = null;
  try { a = name(orig(t)); } catch (e) { ea = e.name + ":" + e.message; }
  try { b = name(ported(t)); } catch (e) { eb = e.name + ":" + e.message; }
  if (a === b && ea === eb) pass++;
  else {
    fail++;
    if (fail <= 10) console.log("FAIL", JSON.stringify(t.slice(0, 120)), "orig:", a, ea, "port:", b, eb);
  }
}
console.log(`${pass}/${pass + fail}`);
process.exit(fail ? 1 : 0);
