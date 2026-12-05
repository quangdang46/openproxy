// Manual parity: JS filters vs Rust port. Run from rust/rtk-filters/.
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
const rs = require("./index.cjs");
const J = await import("../../js/9router/open-sse/rtk/filters/index.js").catch(() => null);

// filters aren't re-exported from index? import each file
const mods = {};
for (const f of ["buildOutput","dedupLog","find","gitDiff","gitLog","gitStatus","grep","ls","readNumbered","searchList","smartTruncate","tree"]) {
  mods[f] = await import(`../../js/9router/open-sse/rtk/filters/${f[0].toLowerCase()+f.slice(1)}.js`);
}

let pass = 0, fail = 0;
const fails = [];
function eq(name, fnName, ...args) {
  const jsFn = mods[fnName][fnName];
  const rsFn = rs[fnName];
  let a, b;
  try { a = { ok: jsFn(...args) }; } catch (e) { a = { err: `${e.name}: ${e.message}` }; }
  try { b = { ok: rsFn(...args) }; } catch (e) { b = { err: e.message }; }
  // normalize rust err prefix
  if (b.err) b.err = b.err.replace(/^Error: /, "");
  const sa = JSON.stringify(a), sb = JSON.stringify(b);
  // loose err compare: strip "TypeError: " prefix differences
  const normErr = (s) => s.replace(/"err":"(?:TypeError|Error): /g, '"err":"');
  if (sa === sb || normErr(sa) === normErr(sb)) { pass++; return; }
  fail++;
  fails.push({ name, args: args.map(x => String(x).slice(0,80)), js: sa.slice(0,300), rs: sb.slice(0,300) });
}

const GIT_DIFF = `diff --git a/src/a.js b/src/a.js
index 111..222 100644
--- a/src/a.js
+++ b/src/a.js
@@ -1,3 +1,4 @@
 line1
-old line
+new line
+another
 line3
\\ No newline at end of file
diff --git a/b.txt b/b.txt
--- a/b.txt
+++ b/b.txt
@@ -0,0 +1,2 @@
+x
+y
`;
const GIT_DIFF_BIG = "diff --git a/f b/f\n" + "@@ -1 +1 @@\n" + Array.from({length:150},(_,i)=>`+l${i}\n`).join("") + "-old\n";
const GIT_STATUS = `## main...origin/main
M  src/a.js
 M src/b.js
?? newfile.txt
A  staged.js
UU conflicted.js
`;
const GIT_STATUS_LONG = `On branch feature/x
Changes to be committed:
	modified:   src/staged.js
Changes not staged for commit:
	modified:   src/mod.js
	deleted:    src/del.js
Untracked files:
	new.js
`;
const LS_OUT = `total 24
drwxr-xr-x  5 user group  4096 Jan  1  2024 .
drwxr-xr-x  3 user group  4096 Jan  1  2024 ..
-rw-r--r--  1 user group  1024 Jan  2 10:30 index.js
drwxr-xr-x  2 user group  4096 Jan  2 10:30 src
-rwxr-xr-x  1 user group  2048 Jan  3  2024 run.sh
lrwxrwxrwx  1 user group    10 Jan  3  2024 link -> target
-rw-r--r--  1 user group   512 Jan  4 11:11 data.json
`;
const GREP_OUT = `src/a.js:10:const x = 1;
src/a.js:20:const y = 2;
README.md:3:# Title
bad line no colon
src/b.js:5:no number here
src/c.js:99:hit
`;
const FIND_OUT = `/home/u/proj/src/a.js
/home/u/proj/src/b.js
/home/u/proj/test/c.test.js
/home/u/proj/package.json
C:\\work\\proj\\file1.txt
C:\\work\\proj\\file2.txt
C:\\work\\proj\\file3.txt
C:\\work\\proj\\file4.txt
C:\\work\\proj\\file5.txt
C:\\work\\proj\\file6.txt
C:\\work\\proj\\file7.txt
C:\\work\\proj\\file8.txt
C:\\work\\proj\\file9.txt
C:\\work\\proj\\file10.txt
C:\\work\\proj\\file11.txt
C:\\work\\proj\\file12.txt
`;
const GIT_LOG = `commit abc1234def5678901234567890abcdef12345678
Author: Dev <d@x.com>
Date:   Mon Jan 1 00:00:00 2024 +0000

    Add feature X

    Longer body text here.
    More body.

diff --git a/f b/f
index 1..2 100644
commit fedcba9876543210fedcba9876543210fedcba98
Author: Dev2 <d2@x.com>
Date:   Tue Jan 2 00:00:00 2024 +0000

    Fix bug Y

 3 files changed, 10 insertions(+), 2 deletions(-)
`;
const GIT_LOG_GRAPH = `* abc1234 subject one
| * def5678 subject two
|/  
* 9999999 subject three
plain line here
`;
const BUILD_LOG = `npm warn deprecated foo@1.0.0
npm warn deprecated bar@2.0.0
npm warn deprecated baz@3.0.0
npm warn deprecated qux@4.0.0
npm warn something else
Compiling serde v1.0
   Compiling tokio v1.0
Downloading crates...
error[E0308]: mismatched types
 --> src/main.rs:10:5
  |
10 |     bad();
  = note: expected i32
error: could not compile app-name

added 152 packages in 5s
found 0 vulnerabilities
`;
const TREE_OUT = `.
├── src
│   ├── a.js
│   └── b.js
└── README.md

3 directories, 5 files
`;
const SEARCH_LIST = `Result of search in '/proj' (total 4 files):
- src/a.js
- src/b.js
- test/c.js
- README.md
`;
const NUMBERED = Array.from({length:300},(_,i)=>`  ${i+1}|line content ${i}`).join("\n");
const LONG_LINES = Array.from({length:400},(_,i)=>`log line ${i}`).join("\n");
const DEDUP = `line1
line1
line1
line2


line3
line3
`;

for (const [name, fn, args] of [
  ["buildOutput npm", "buildOutput", [BUILD_LOG]],
  ["buildOutput empty-ish", "buildOutput", ["hello\nworld\n"]],
  ["dedupLog", "dedupLog", [DEDUP]],
  ["dedupLog long", "dedupLog", [LONG_LINES]],
  ["find unix+win", "find", [FIND_OUT]],
  ["find single", "find", ["x"]],
  ["find empty", "find", ["\n\n"]],
  ["gitDiff", "gitDiff", [GIT_DIFF]],
  ["gitDiff big", "gitDiff", [GIT_DIFF_BIG]],
  ["gitDiff maxLines", "gitDiff", [GIT_DIFF, 20]],
  ["gitDiff maxLines null", "gitDiff", [GIT_DIFF, null]],
  ["gitLog", "gitLog", [GIT_LOG]],
  ["gitLog graph", "gitLog", [GIT_LOG_GRAPH]],
  ["gitLog oneline", "gitLog", ["abc1234 subject here\ndef5678 another\n"]],
  ["gitLog maxLines", "gitLog", [GIT_LOG, 5]],
  ["gitStatus porcelain", "gitStatus", [GIT_STATUS]],
  ["gitStatus long", "gitStatus", [GIT_STATUS_LONG]],
  ["gitStatus clean", "gitStatus", ["\n"]],
  ["gitStatus branch only", "gitStatus", ["## main"]],
  ["grep", "grep", [GREP_OUT]],
  ["grep none", "grep", ["no colons here\njust text\n"]],
  ["ls", "ls", [LS_OUT]],
  ["ls empty", "ls", ["total 0\n"]],
  ["readNumbered", "readNumbered", [NUMBERED]],
  ["readNumbered short", "readNumbered", ["  1|a\n  2|b\n"]],
  ["searchList", "searchList", [SEARCH_LIST]],
  ["searchList noheader", "searchList", ["random\n- a/b.js\n"]],
  ["smartTruncate", "smartTruncate", [LONG_LINES]],
  ["smartTruncate short", "smartTruncate", ["a\nb\nc\n"]],
  ["tree", "tree", [TREE_OUT]],
  ["tree long", "tree", [Array.from({length:250},(_,i)=>`dir${i}/`).join("\n")]],
  ["non-string input", "grep", [42]],
  ["null input", "find", [null]],
  ["undefined input", "ls", [undefined]],
]) eq(name, fn, ...args);

console.log(`${pass} pass, ${fail} fail`);
for (const f of fails.slice(0,10)) {
  console.log("FAIL", f.name);
  console.log("  js:", f.js);
  console.log("  rs:", f.rs);
}
