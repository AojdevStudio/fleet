// Sizes the web bundle in dist/assets and, with --check, fails when it grows past the budget.
//
// The bundle loads from disk inside the app, so its size isn't what limits launch: the 2026-12-11
// measurement on the M5 (scripts/perf/measure.ts) put first data at 0.24 s on demo data. The
// budget sits just above the size measured then, so growth is a decision, not an accident. A Vite
// build of the same source and lockfile gives the same bytes, so the check can't flake. Raise a
// budget in the change that needs it, and say why in that PR.
//
// Usage: node scripts/bundle-size.mjs [--check] [dist dir]   (default dist; build it first)
import { readdirSync, readFileSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { gzipSync } from "node:zlib";

/**
 * Raw bytes, measured on origin/main 2026-12-11 at 460,171 (JS) and 33,207 (CSS), with about 2 % headroom.
 * 2026-12-15, host kinds: the demo fixture gained four hosts (+16 KB JS) and the kind groups added code
 * (+2.4 KB JS, +77 B CSS), measured at 479,602 (JS) and 34,065 (CSS). The budget sits just above that.
 * 2026-12-16, broker board: the demo fixture gained a thread board (the JSON grew by 5.8 KB), measured at
 * 482,143 (JS). No CSS changed. The JS budget sits just above that.
 * 2026-12-16, Load balancing view: the pane, its text table, the machine line and the Fleet service
 * setting grew the JS from 482,160 to 492,405 and the CSS from 34,065 to 34,476. Both budgets sit
 * at the next round step above that.
 * 2026-12-16, Load balancing review fixes: verdict labels from the broker rules and a settings form
 * that reads back the stored setting grew the JS from 492,405 to 492,678. No CSS changed. The JS
 * budget sits at the next round step above that.
 * 2026-12-17, Load balancing mock B parts: the set-up steps, Try again, the shared limits, the waiting
 * count, the machine line's link and a preview switch for the broker state grew the JS from 492,791 to
 * 495,309 and the CSS from 34,476 to 34,629. Both budgets sit at the next round step above that.
 * 2026-12-17, Settings and Load balancing UX redesign: inline Load balancing setup with Test & Save,
 * native macOS sidebar Settings, T3 Code readiness, GitHub per-repo scan diagnostics, Checks-off node
 * banner with Enable checks and Fix with agent briefs grew the JS from 495,309 to 509,052 and the CSS
 * from 34,629 to 35,094. Both budgets sit at the next round step above that.
 * 2026-12-22, Projects page: the page, its text and command helpers (+4.2 KB) and its demo rows (+1.4 KB)
 * grew the JS from 509,250 to 514,846. No CSS changed. The JS budget sits at the next round step above that.
 * 2026-12-24, Overview page: the page, its rules for saved health and drift results and the top bar, with its
 * demo rows (+2.0 KB), grew the JS from 515,520 to 532,504 and the CSS from 35,094 to 35,439. The JS
 * budget sits at the next round step above that.
 * 2026-12-26, lost pool jobs: two demo jobs and their issue (+1.8 KB) and the pool text on the job board and
 * Queued jobs grew the JS from 532,504 to 534,639. No CSS changed. The JS budget sits at the next round
 * step above that.
 */
export const BUDGET = { js: 535_000, css: 36_000 };

/** Raw and gzip bytes of the JS and CSS files in `<dist>/assets`. */
export function measureBundle(dist) {
  const assets = join(dist, "assets");
  const files = readdirSync(assets);
  const size = (ext) =>
    files
      .filter((f) => f.endsWith(ext))
      .reduce(
        (acc, f) => {
          const bytes = readFileSync(join(assets, f));
          return { raw: acc.raw + bytes.length, gzip: acc.gzip + gzipSync(bytes, { level: 9 }).length };
        },
        { raw: 0, gzip: 0 },
      );
  return { js: size(".js"), css: size(".css") };
}

// Run as a script, not imported (the perf harness imports measureBundle).
if (import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  const args = process.argv.slice(2);
  const check = args.includes("--check");
  const dist = args.find((a) => a !== "--check") ?? "dist";
  const bundle = measureBundle(dist);
  let over = false;
  for (const kind of ["js", "css"]) {
    const { raw, gzip } = bundle[kind];
    const fits = raw <= BUDGET[kind];
    over ||= !fits;
    console.log(`${kind}: ${raw} bytes (gzip ${gzip}), budget ${BUDGET[kind]}${fits ? "" : "  OVER BUDGET"}`);
  }
  if (check && over) {
    console.error("bundle-size: the web bundle grew past its budget. Find what grew, or raise BUDGET in scripts/bundle-size.mjs and say why.");
    process.exit(1);
  }
}
