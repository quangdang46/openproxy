#!/usr/bin/env node
/**
 * generate-sbom.mjs — CycloneDX 1.5 SBOM from the two lockfiles.
 *
 * Sources (no new dependencies, Node built-ins only, no network):
 *   - Cargo.lock          every [[package]] (workspace crates included)
 *   - web/pnpm-lock.yaml  every packages: entry (all platform variants)
 * Dependency edges come from Cargo.lock `dependencies` arrays and the
 * pnpm-lock `snapshots:` / `importers:` sections (peer suffixes merged
 * into the base name@version component).
 *
 * Licenses are NOT in either lockfile, so they are enriched locally
 * when possible and reported as NOASSERTION otherwise:
 *   - Rust: `cargo metadata --locked --offline` (tried on PATH, then
 *     ~/.cargo/bin/cargo); workspace crates take MIT from the root
 *     LICENSE file (their manifests declare no license field).
 *   - Web: exact name@version matches under web/node_modules/.pnpm.
 *     Platform variants that are not installed on this host therefore
 *     stay NOASSERTION in the SBOM (see docs/dependency-audit.md for
 *     the registry-checked inventory of those).
 * Pass --no-license-enrichment to skip both lookups (all NOASSERTION).
 *
 * Usage:
 *   node scripts/generate-sbom.mjs [--out <path>] [--check]
 *                                  [--no-license-enrichment]
 * Default output is dist/sbom.cdx.json (dist/ is gitignored; the SBOM
 * is a generated artifact, regenerate it per release instead of
 * committing it). --check validates and prints the summary without
 * writing. Set SOURCE_DATE_EPOCH for a reproducible timestamp.
 * Exit code is non-zero if validation fails (duplicate bom-refs,
 * dangling dependency edges, malformed hashes, count drift).
 */
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(path.join(ROOT, rel), "utf8");

// ------------------------------------------------------------------ args
let out = path.join(ROOT, "dist", "sbom.cdx.json");
let checkOnly = false;
let enrich = true;
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  const a = argv[i];
  if (a === "--out") out = path.resolve(argv[++i] ?? "");
  else if (a === "--check") checkOnly = true;
  else if (a === "--no-license-enrichment") enrich = false;
  else if (a === "--help" || a === "-h") {
    console.log("usage: node scripts/generate-sbom.mjs [--out <path>] [--check] [--no-license-enrichment]");
    process.exit(0);
  } else {
    console.error(`unknown argument: ${a}`);
    process.exit(2);
  }
}

// -------------------------------------------------------------- helpers
const stripPeer = (s) => {
  const i = s.indexOf("(");
  return i === -1 ? s : s.slice(0, i);
};
const unquote = (s) => {
  s = s.trim();
  if ((s.startsWith("'") && s.endsWith("'")) || (s.startsWith('"') && s.endsWith('"')))
    return s.slice(1, -1).replace(/''/g, "'");
  return s;
};
// Cargo's legacy "MIT/Apache-2.0" spelling means OR.
const normalizeLicense = (expr) => expr.replace(/\s*\/\s*/g, " OR ").trim();
const licenseField = (expr) => [{ expression: expr ? normalizeLicense(expr) : "NOASSERTION" }];

// ----------------------------------------------------------------- Rust
function parseCargoLock() {
  const pkgs = [];
  let cur = null;
  let inDeps = false;
  for (const line of read("Cargo.lock").split("\n")) {
    if (line === "[[package]]") {
      cur = { dependencies: [] };
      pkgs.push(cur);
      inDeps = false;
      continue;
    }
    if (!cur) continue;
    if (inDeps) {
      const m = line.match(/^\s+"([^"]+)",?\s*$/);
      if (m) cur.dependencies.push(m[1]);
      else if (line.trim() === "]") inDeps = false;
      continue;
    }
    const kv = line.match(/^(name|version|source|checksum) = "([^"]*)"$/);
    if (kv) cur[kv[1]] = kv[2];
    else if (line === "dependencies = [") inDeps = true;
  }
  return pkgs.filter((p) => p.name && p.version);
}

function cargoLicenses() {
  const candidates = ["cargo", path.join(os.homedir(), ".cargo", "bin", "cargo")];
  for (const bin of candidates) {
    try {
      const stdout = execFileSync(
        bin,
        ["metadata", "--locked", "--offline", "--format-version", "1"],
        { cwd: ROOT, encoding: "utf8", maxBuffer: 64 * 1024 * 1024, stdio: ["ignore", "pipe", "ignore"] },
      );
      const meta = JSON.parse(stdout);
      const map = new Map();
      for (const p of meta.packages) if (p.license) map.set(`${p.name}@${p.version}`, p.license);
      return map;
    } catch {
      // try next candidate / fall through to NOASSERTION
    }
  }
  return new Map();
}

// ------------------------------------------------------------------ Web
function pnpmSections() {
  const sections = new Map();
  let cur = null;
  for (const line of read("web/pnpm-lock.yaml").split("\n")) {
    const m = line.match(/^([A-Za-z][\w-]*):\s*$/);
    if (m) {
      cur = m[1];
      sections.set(cur, []);
    } else if (cur) sections.get(cur).push(line);
  }
  return sections;
}

// "  'name@1.2.3':" / "  name@1.2.3:" / "  'name@1.2.3(peer)': {}"
const KEY2 = /^ {2}(?:'([^']+)'|(\S[^:]*)):(?:\s.*)?$/;

function parsePnpmPackages(lines) {
  const pkgs = new Map(); // name@version -> {name, version, integrity, platform}
  let cur = null;
  for (const line of lines) {
    const k = line.match(KEY2);
    if (k) {
      const key = k[1] ?? k[2];
      const at = key.lastIndexOf("@");
      cur = { name: key.slice(0, at), version: key.slice(at + 1), platform: [] };
      pkgs.set(key, cur);
      continue;
    }
    if (!cur) continue;
    const integrity = line.match(/^ {4}resolution: \{integrity: (sha512-[^}]+)\}/);
    if (integrity) cur.integrity = integrity[1];
    const plat = line.match(/^ {4}(cpu|os|libc): \[(.+)\]$/);
    if (plat) cur.platform.push(`${plat[1]}=${plat[2]}`);
  }
  return pkgs;
}

function parsePnpmEdges(snapshotLines, importerLines) {
  const edges = new Map(); // base name@version -> Set<name@version>
  const add = (from, to) => {
    if (!edges.has(from)) edges.set(from, new Set());
    edges.get(from).add(to);
  };
  let from = null;
  let inDeps = false;
  for (const line of snapshotLines) {
    const k = line.match(KEY2);
    if (k) {
      from = stripPeer(k[1] ?? k[2]);
      inDeps = false;
      continue;
    }
    if (/^ {4}(dependencies|optionalDependencies):\s*$/.test(line)) {
      inDeps = true;
      continue;
    }
    if (/^ {4}\S/.test(line)) inDeps = false;
    if (inDeps && from) {
      const d = line.match(/^ {6}(?:'([^']+)'|([^:]+)):\s*(.+)$/);
      if (d) add(from, `${(d[1] ?? d[2]).trim()}@${stripPeer(unquote(d[3]))}`);
    }
  }
  // Direct importer dependencies (root -> these).
  const direct = new Set();
  let section = null;
  let name = null;
  for (const line of importerLines) {
    if (/^ {4}(dependencies|devDependencies|optionalDependencies):\s*$/.test(line)) {
      section = true;
      continue;
    }
    if (/^ {2,4}\S/.test(line) && !/^ {6}/.test(line)) section = false;
    if (!section) continue;
    const n = line.match(/^ {6}(?:'([^']+)'|([^:]+)):\s*$/);
    if (n) name = (n[1] ?? n[2]).trim();
    const v = line.match(/^ {8}version:\s*(.+)$/);
    if (v && name) direct.add(`${name}@${stripPeer(unquote(v[1]))}`);
  }
  return { edges, direct };
}

function webLicenses() {
  const map = new Map();
  const store = path.join(ROOT, "web", "node_modules", ".pnpm");
  if (!existsSync(store)) return map;
  const norm = (lic) => {
    if (!lic) return null;
    if (typeof lic === "string") return lic;
    if (Array.isArray(lic)) return lic.map(norm).filter(Boolean).join(" OR ") || null;
    return lic.type ?? null;
  };
  for (const entry of readdirSync(store)) {
    const nm = path.join(store, entry, "node_modules");
    if (!existsSync(nm)) continue;
    const dirs = [];
    for (const e of readdirSync(nm)) {
      if (e.startsWith("@")) {
        const scope = path.join(nm, e);
        for (const sub of readdirSync(scope)) dirs.push(path.join(scope, sub));
      } else dirs.push(path.join(nm, e));
    }
    for (const dir of dirs) {
      try {
        const pkg = JSON.parse(readFileSync(path.join(dir, "package.json"), "utf8"));
        const lic = norm(pkg.license ?? pkg.licenses);
        if (pkg.name && pkg.version && lic) map.set(`${pkg.name}@${pkg.version}`, lic);
      } catch {
        // not a package dir / unreadable: license stays NOASSERTION
      }
    }
  }
  return map;
}

// ---------------------------------------------------------------- build
const cargoPkgs = parseCargoLock();
const sections = pnpmSections();
const npmPkgs = parsePnpmPackages(sections.get("packages") ?? []);
const { edges: npmEdges, direct: npmDirect } = parsePnpmEdges(
  sections.get("snapshots") ?? [],
  sections.get("importers") ?? [],
);

const rustLic = enrich ? cargoLicenses() : new Map();
const npmLic = enrich ? webLicenses() : new Map();
const rootLicense = enrich && /^MIT License/.test(read("LICENSE")) ? "MIT" : null;

const versionMatch = read("Cargo.toml").match(/\[workspace\.package\][\s\S]*?^version = "([^"]+)"/m);
const rootVersion = versionMatch?.[1] ?? "0.0.0";
const ROOT_REF = `pkg:generic/openproxy@${rootVersion}`;

const components = [];
const dependencies = [];
const stats = {
  cargo: 0, cargoWorkspace: 0, cargoLicensed: 0,
  npm: 0, npmLicensed: 0, edges: 0, unresolved: [],
};

// Rust components + edges. Cargo.lock dep strings: "name",
// "name version", or "name version (source)".
const cargoByKey = new Map();
const cargoByName = new Map();
for (const p of cargoPkgs) {
  const ref = `pkg:cargo/${p.name}@${p.version}`;
  cargoByKey.set(`${p.name}@${p.version}`, ref);
  if (!cargoByName.has(p.name)) cargoByName.set(p.name, []);
  cargoByName.get(p.name).push(ref);
}
for (const p of cargoPkgs) {
  const workspace = !p.source;
  const lic = rustLic.get(`${p.name}@${p.version}`) ?? (workspace ? rootLicense : null);
  stats.cargo++;
  if (workspace) stats.cargoWorkspace++;
  if (lic) stats.cargoLicensed++;
  components.push({
    type: workspace ? "application" : "library",
    "bom-ref": cargoByKey.get(`${p.name}@${p.version}`),
    name: p.name,
    version: p.version,
    purl: cargoByKey.get(`${p.name}@${p.version}`),
    licenses: licenseField(lic),
    ...(p.checksum ? { hashes: [{ alg: "SHA-256", content: p.checksum }] } : {}),
    properties: [
      { name: "openproxy:ecosystem", value: "cargo" },
      { name: "openproxy:workspace", value: String(workspace) },
      ...(workspace && lic ? [{ name: "openproxy:license-source", value: "root LICENSE (manifest declares none)" }] : []),
    ],
  });
  const deps = new Set();
  for (const d of p.dependencies) {
    const m = d.match(/^(\S+)(?: (\S+))?(?: \(.+\))?$/);
    const ref = m?.[2]
      ? cargoByKey.get(`${m[1]}@${m[2]}`)
      : cargoByName.get(m?.[1])?.length === 1
        ? cargoByName.get(m[1])[0]
        : null;
    if (ref) deps.add(ref);
    else stats.unresolved.push(`cargo ${p.name}@${p.version} -> ${d}`);
  }
  dependencies.push({ ref: cargoByKey.get(`${p.name}@${p.version}`), dependsOn: [...deps].sort() });
  stats.edges += deps.size;
}

// Web components + edges.
const npmRef = (key) => {
  const at = key.lastIndexOf("@");
  const name = key.slice(0, at);
  const ver = key.slice(at + 1);
  return `pkg:npm/${name.replace("@", "%40")}@${ver}`;
};
for (const [key, p] of [...npmPkgs.entries()].sort()) {
  const lic = npmLic.get(key) ?? null;
  stats.npm++;
  if (lic) stats.npmLicensed++;
  const scoped = p.name.startsWith("@");
  components.push({
    type: "library",
    "bom-ref": npmRef(key),
    ...(scoped ? { group: p.name.slice(0, p.name.indexOf("/")), name: p.name.slice(p.name.indexOf("/") + 1) } : { name: p.name }),
    version: p.version,
    purl: npmRef(key),
    licenses: licenseField(lic),
    ...(p.integrity
      ? { hashes: [{ alg: "SHA-512", content: Buffer.from(p.integrity.slice(7), "base64").toString("hex") }] }
      : {}),
    properties: [
      { name: "openproxy:ecosystem", value: "npm" },
      ...(p.platform.length ? [{ name: "openproxy:platform", value: p.platform.join(" ") }] : []),
    ],
  });
  const deps = new Set();
  for (const to of npmEdges.get(key) ?? []) {
    if (npmPkgs.has(to)) deps.add(npmRef(to));
    else stats.unresolved.push(`npm ${key} -> ${to}`);
  }
  dependencies.push({ ref: npmRef(key), dependsOn: [...deps].sort() });
  stats.edges += deps.size;
}

// Root: workspace crates + direct web dependencies.
const rootDeps = new Set();
for (const p of cargoPkgs) if (!p.source) rootDeps.add(cargoByKey.get(`${p.name}@${p.version}`));
for (const key of npmDirect) {
  if (npmPkgs.has(key)) rootDeps.add(npmRef(key));
  else stats.unresolved.push(`root -> npm ${key}`);
}
dependencies.unshift({ ref: ROOT_REF, dependsOn: [...rootDeps].sort() });
stats.edges += rootDeps.size;
components.sort((a, b) => a["bom-ref"].localeCompare(b["bom-ref"]));
dependencies.sort((a, b) => (a.ref === ROOT_REF ? -1 : b.ref === ROOT_REF ? 1 : a.ref.localeCompare(b.ref)));

const epoch = process.env.SOURCE_DATE_EPOCH;
const sbom = {
  bomFormat: "CycloneDX",
  specVersion: "1.5",
  version: 1,
  metadata: {
    timestamp: new Date(epoch ? Number(epoch) * 1000 : Date.now()).toISOString(),
    tools: [{ vendor: "openproxy", name: "scripts/generate-sbom.mjs", version: rootVersion }],
    component: {
      type: "application",
      "bom-ref": ROOT_REF,
      name: "openproxy",
      version: rootVersion,
      licenses: licenseField(rootLicense),
    },
  },
  components,
  dependencies,
};

// ------------------------------------------------------------- validate
const errors = [];
const refs = new Set([ROOT_REF]);
for (const c of components) {
  if (refs.has(c["bom-ref"])) errors.push(`duplicate bom-ref ${c["bom-ref"]}`);
  refs.add(c["bom-ref"]);
  for (const h of c.hashes ?? []) {
    const len = h.alg === "SHA-256" ? 64 : 128;
    if (!new RegExp(`^[0-9a-f]{${len}}$`).test(h.content)) errors.push(`bad ${h.alg} hash on ${c["bom-ref"]}`);
  }
  if (!c.licenses?.[0]?.expression) errors.push(`missing license expression on ${c["bom-ref"]}`);
}
for (const d of dependencies)
  for (const to of d.dependsOn) if (!refs.has(to)) errors.push(`dangling edge ${d.ref} -> ${to}`);
if (stats.cargo !== cargoPkgs.length || stats.npm !== npmPkgs.size)
  errors.push("component count drift vs lockfiles");
if (stats.unresolved.length) errors.push(`${stats.unresolved.length} unresolved dependency edges`);
if (npmDirect.size === 0) errors.push("no direct web dependencies parsed from importers:");

const summary =
  `sbom: ${components.length} components ` +
  `(cargo ${stats.cargo} incl. ${stats.cargoWorkspace} workspace, npm ${stats.npm}), ` +
  `${stats.edges} dependency edges, licenses enriched ` +
  `cargo ${stats.cargoLicensed}/${stats.cargo}, npm ${stats.npmLicensed}/${stats.npm}` +
  (enrich ? "" : " (enrichment disabled)");

if (errors.length) {
  console.error(summary);
  for (const e of errors.slice(0, 20)) console.error(`error: ${e}`);
  for (const u of stats.unresolved.slice(0, 20)) console.error(`unresolved: ${u}`);
  process.exit(1);
}

if (checkOnly) {
  console.log(`${summary}; validation ok (check only, nothing written)`);
} else {
  mkdirSync(path.dirname(out), { recursive: true });
  const json = JSON.stringify(sbom, null, 2) + "\n";
  writeFileSync(out, json);
  console.log(`${summary}; validation ok; wrote ${path.relative(ROOT, out)} (${json.length} bytes)`);
}
