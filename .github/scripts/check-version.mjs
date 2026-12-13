#!/usr/bin/env node
// Version single-source-of-truth check.
//
// The product version lives in the root Cargo.toml
// [workspace.package].version; every crate inherits it
// (version.workspace = true) and web/package.json carries the same
// value for the dashboard build. This script fails when any of
// those drift, and — when given a release tag argument — when the
// tag does not match. Used by ci.yml (every push/PR) and
// release.yml (tag validation). See docs/build-and-release.md
// "Versioning and release tagging".
//
// Usage: node .github/scripts/check-version.mjs [vX.Y.Z]
// Emits `version=<version>` to $GITHUB_OUTPUT when set.

import { appendFileSync, readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const fail = (msg) => {
  console.error(`check-version: ${msg}`);
  process.exit(1);
};

const cargoToml = readFileSync(join(root, "Cargo.toml"), "utf8");
const wsMatch = cargoToml.match(
  /\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"/m,
);
if (!wsMatch) fail("no [workspace.package] version in root Cargo.toml");
const version = wsMatch[1];
if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/.test(version)) {
  fail(`workspace version "${version}" is not semver (no build metadata)`);
}

const webVersion = JSON.parse(
  readFileSync(join(root, "web", "package.json"), "utf8"),
).version;
if (webVersion !== version) {
  fail(
    `web/package.json version ${webVersion} != workspace version ${version}; ` +
      "bump both in one commit",
  );
}

for (const crate of readdirSync(join(root, "crates"), { withFileTypes: true })) {
  if (!crate.isDirectory()) continue;
  const manifest = readFileSync(
    join(root, "crates", crate.name, "Cargo.toml"),
    "utf8",
  );
  if (/^version\s*=/m.test(manifest)) {
    fail(
      `crates/${crate.name}/Cargo.toml declares its own version; ` +
        "use version.workspace = true",
    );
  }
  if (!/^version\.workspace\s*=\s*true$/m.test(manifest)) {
    fail(`crates/${crate.name}/Cargo.toml does not inherit the workspace version`);
  }
}

const tag = process.argv[2];
if (tag !== undefined) {
  if (tag !== `v${version}`) {
    fail(`release tag ${tag} does not match workspace version v${version}`);
  }
}

console.log(`check-version: OK ${version} (workspace = web = all crates${tag ? ` = tag ${tag}` : ""})`);
if (process.env.GITHUB_OUTPUT) {
  appendFileSync(process.env.GITHUB_OUTPUT, `version=${version}\n`);
}
