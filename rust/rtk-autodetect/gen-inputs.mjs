// Generates inputs.jsonl for rust/rtk-autodetect by enumerating detection
// inputs (run `rust-anything record . --count 0 --inputs inputs.jsonl` with the
// ORIGINAL autodetect.js in place to produce cases.jsonl).
// Run from rust/rtk-autodetect/: node gen-inputs.mjs
// Generates cases.jsonl for rust/rtk-autodetect by running the ORIGINAL
// autoDetectFilter (git copy) and recording the selected filter's name —
// the observable selection — or the throw. Run from js/9router/:
//   node open-sse/rtk/.gen-autodetect-cases.mjs > ../../rust/rtk-autodetect/cases.jsonl
import { writeFileSync } from "node:fs";

const name = (f) => (f ? f.filterName || f.name || null : null);
const inputs = [];
const add = (...args) => inputs.push(args);

const texts = [
  "commit abc1234\nAuthor: x\nDate: y\n\n    msg",
  "diff --git a/x b/x\nindex 1..2\n@@ -1 +1 @@",
  "@@ -1,2 +1,2 @@ only hunk",
  "On branch main\nChanges not staged for commit",
  "nothing to commit, working tree clean",
  "Untracked files:\n  foo.js",
  "Changes to be committed:\n  x",
  "npm warn deprecated foo@1.0.0",
  "yarn error Command failed",
  "  Compiling serde v1.0.0",
  "Downloading crates ...",
  "added 42 packages in 3s",
  "[ERROR] something broke",
  "BUILD SUCCESS",
  "BUILD FAILED",
  "  Finished release [optimized] target(s)",
  "Successfully installed numpy",
  "ERROR: cannot find module",
  "npm ERR! code E404",
  "src/a.js:10:const x = 1\nsrc/b.js:20:const y =2\nfoo:bar:baz",
  "./src/a.js\n./src/b.js\n./src/c.js",
  "/abs/path/a\n/abs/path/b\n/abs/path/c",
  "C:\\Users\\me\\file.js\nC:\\other\\x.js\nC:\\third\\y.js",
  "src/file.js:10:err\nother:20:x\nthird:30:y",
  "├── dir\n│   ├── sub\n└── end",
  "total 42\n-rw-r--r-- 1 u g 100 Jan 1 a.txt",
  "-rw-r--r-- 1 u g 1 a\n-rw-r--r-- 1 u g 2 b\ndrwxr-xr-x 1 u g 3 c",
  "Result of search in 'src' (total 5 files):\n- a.js",
  "Result of search in 'x' (total 1 file):\n- a",
  "  1|line one\n  2|line two\n  3|line three\n  4|l4\n  5|l5\n  6|l6",
  "a\nb\nc\nd\ne",
  "x\nx\nx\nx\nx\ny\nz",
  "a\r\nb\r\nc",
  "commit ABC1234\nmore",
  "commit abc123\nmore",
  "commit abcdef1234567890abcdef1234567890abcdef12 toolong",
  " M file.js\n?? new.txt\n M other.js",
  " M a\n M b\n M c\n M d\n M e\n M f",
  "",
  "short",
  "NPM WARN something",
  "  compiling lowercase\nmore",
  "ADDED 3 package things",
  "added x package nope",
  "Successfully BUILT it",
  "error: lowercase",
  "   Finished   spaced",
];
for (const t of texts) add(t);
for (const t of [null, undefined, 5, true, {}, [], { length: 2000 }, { length: 5 }, ["diff --git a b"], ["a", "b", "c"], 0, false, "0", "diff --git a b\n" + "x\n".repeat(300)]) add(t);

// deterministic fuzz sample (same generator as .fuzz-autodetect.mjs)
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
  "random text", "", " ", "\t", "emoji 😀 test", "x".repeat(50), "0".repeat(30),
];
const SEPS = ["\n", "\r\n", "\r", "\u2028", "\u2029", "\n\n"];
for (let i = 0; i < 400; i++) {
  const n = 1 + Math.floor(rnd() * 12);
  let t = "";
  for (let j = 0; j < n; j++) t += pick(FRAGS) + pick(SEPS);
  if (rnd() < 0.15) t = "x".repeat(900 + Math.floor(rnd() * 500)) + t;
  if (rnd() < 0.1) t += "y".repeat(300);
  add(t);
}

const lines = inputs.map((args) => JSON.stringify({ fn: "autoDetectFilter", args }));
writeFileSync(new URL("./inputs.jsonl", import.meta.url), lines.join("\n") + "\n");
console.log(`wrote ${lines.length} inputs`);
