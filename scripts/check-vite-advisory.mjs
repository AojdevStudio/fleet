// Fails when pnpm-lock.yaml resolves a Vite release with the dev-server RCE.
//
// GHSA-p4f5-76q4-ffq7 (CVE-2026-140097), exploited since 2026-12-10: unescaped IDs in the
// `__vite-browser-external:` and `__vite-optional-peer-dep:` virtual modules let one request read
// files and run code in a network-reachable dev server, and `pnpm dev` starts one. Fixed in
// vite 6.4.6, 7.3.8, 8.1.7, 8.2.5, 8.3.7 and vite-plus 1.5.1. Vite 4 and 5 get no fix.
//
// Usage: node scripts/check-vite-advisory.mjs [lockfile]   (default pnpm-lock.yaml)
import { readFileSync } from "node:fs";

/** @param {"vite" | "vite-plus"} pkg @param {string} version */
export function isAffected(pkg, version) {
  const m = /^(\d+)\.(\d+)\.(\d+)/.exec(version);
  if (!m) throw new Error(`unreadable ${pkg} version "${version}"`);
  const [major, minor, patch] = [Number(m[1]), Number(m[2]), Number(m[3])];
  const below = (fixMinor, fixPatch) => minor < fixMinor || (minor === fixMinor && patch < fixPatch);
  if (pkg === "vite-plus") return major < 1 || (major === 1 && below(5, 1));
  if (major === 6) return below(4, 6);
  if (major === 7) return below(3, 8);
  if (major === 8) return minor <= 1 ? below(1, 7) : minor === 2 ? below(2, 5) : minor === 3 ? below(3, 7) : false;
  return major < 6;
}

/** Every vite and vite-plus release a pnpm v9 lockfile resolves, as "pkg@version". @param {string} text */
export function resolved(text) {
  const found = new Set();
  for (const [, pkg, version] of text.matchAll(/^ {2}'?(vite|vite-plus)@(\d[^(':\s]*)/gm)) found.add(`${pkg}@${version}`);
  return [...found];
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const path = process.argv[2] ?? "pnpm-lock.yaml";
  const bad = resolved(readFileSync(path, "utf8")).filter((id) => {
    const at = id.lastIndexOf("@");
    return isAffected(/** @type {"vite" | "vite-plus"} */ (id.slice(0, at)), id.slice(at + 1));
  });
  for (const id of bad) console.error(`${path}: ${id} has the dev-server RCE (GHSA-p4f5-76q4-ffq7); move to a fixed release`);
  console.log(`check-vite-advisory: ${path} read, ${bad.length} problems`);
  process.exit(bad.length ? 1 : 0);
}
