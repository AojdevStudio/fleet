// Fails when pnpm-lock.yaml resolves a Vite release with the dev-server RCE.
//
// GHSA-p4f5-76q4-ffq7 (CVE-2026-140097), exploited since 2026-12-10: unescaped IDs in the
// `__vite-browser-external:` and `__vite-optional-peer-dep:` virtual modules let one request read
// files and run code in a network-reachable dev server, and `pnpm dev` starts one. Fixed in
// vite 6.4.6, 7.3.8, 8.1.7, 8.2.5, 8.3.7 and vite-plus 1.5.1. Vite 4 and 5 get no fix.
// It also fails when it finds no vite at all, so a lockfile format change cannot pass unread.
//
// Usage: node scripts/check-vite-advisory.mjs [lockfile]   (default pnpm-lock.yaml)
import { readFileSync } from "node:fs";

/** [major, minor, patch, prerelease] of a release number, or an error for anything else. */
function parse(pkg, version) {
  // The whole string must be SemVer, so 7.3.8.1 or 7.3.8beta is unreadable, never 7.3.8.
  const m = /^(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$/.exec(version);
  if (!m) throw new Error(`unreadable ${pkg} version "${version}"`);
  return [Number(m[1]), Number(m[2]), Number(m[3]), m[4] ?? ""];
}

/** True when version sorts below floor. A prerelease sorts below its own release. */
function below(version, floor) {
  const [a, b] = [parse("", version), parse("", floor)];
  for (let i = 0; i < 3; i++) if (a[i] !== b[i]) return a[i] < b[i];
  return a[3] !== "" && b[3] === "";
}

/** The first clean release of the version's line, or null when the whole line is affected. */
function fixedFloor(pkg, version) {
  const [major, minor] = parse(pkg, version);
  const lineStart = `${major}.${minor}.0`;
  if (pkg === "vite-plus") {
    if (major < 1 || (major === 1 && minor < 5)) return null;
    return major === 1 && minor === 5 ? "1.5.1" : lineStart;
  }
  if (major < 6 || (major === 6 && minor < 4) || (major === 7 && minor < 3)) return null;
  const fixes = { "6.4": "6.4.6", "7.3": "7.3.8", "8.0": "8.1.7", "8.1": "8.1.7", "8.2": "8.2.5", "8.3": "8.3.7" };
  return fixes[`${major}.${minor}`] ?? lineStart;
}

const isAffected = (pkg, version) => {
  const floor = fixedFloor(pkg, version);
  return floor === null || below(version, floor);
};

const path = process.argv[2] ?? "pnpm-lock.yaml";
const text = readFileSync(path, "utf8");
// pnpm v9 keys under packages: and snapshots:, such as `  vite@7.3.8:` or `  vite@7.3.8(@types/node@22.20.5):`.
const found = new Set([...text.matchAll(/^ {2}'?(vite|vite-plus)@([^(':\s]+)/gm)].map(([, pkg, version]) => `${pkg}@${version}`));
const problems = [];
if (![...found].some((id) => id.startsWith("vite@"))) problems.push(`${path}: no vite entry found; this check cannot read the lockfile`);
for (const id of found) {
  const at = id.lastIndexOf("@");
  const [pkg, version] = [id.slice(0, at), id.slice(at + 1)];
  try {
    if (isAffected(pkg, version)) problems.push(`${path}: ${id} has the dev-server RCE (GHSA-p4f5-76q4-ffq7); move to a fixed release`);
  } catch (error) {
    problems.push(`${path}: ${error.message}`);
  }
}
for (const line of problems) console.error(line);
console.log(`check-vite-advisory: ${path} read, ${found.size} vite entries, ${problems.length} problems`);
process.exit(problems.length ? 1 : 0);
