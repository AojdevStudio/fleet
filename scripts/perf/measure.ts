#!/usr/bin/env bun
// The local performance harness. It launches a built Runner Dashboard with its own HOME and times
// what a user waits for, through the local HTTP API (docs/HTTP_API.md). macOS only, run with bun.
//
//   bun scripts/perf/measure.ts --app <path/Runner Dashboard.app> [options]
//
//   --demo                 demo data (no network): stable launch and idle numbers
//   --inventory <toml>     live data from this inventory; the GitHub account is its [organization]
//   --account-kind <k>     user (default) or organization, for that account
//   --phases <list>        launch,refresh,idle,cadence,bundle (default: all but cadence)
//   --runs <n>             app launches (default 5); idle and cadence use the first --idle-runs
//   --idle-runs <n>        launches that also measure idle (default 3)
//   --idle <secs>          idle window (default 120)
//   --cadence <secs>       cadence window (default 200)
//   --checkout <dir>       checkout whose dist/ the bundle phase sizes, with scripts/bundle-size.mjs
//   --out <file.json>      write every sample and the summary
//
// Each launch gets a fresh HOME, so settings, history and WebKit storage never touch the user's,
// and it uses API port 0, so it never meets the user's running copy. It reads GitHub with the
// existing gh login (GH_CONFIG_DIR) and SSH with the existing ~/.ssh trust (ssh reads the
// account's home, not HOME). Every phase is read-only: the only POST is a `refresh` check. The
// harness quits each app it starts, and only that one.
//
// CPU is percent of one core, from each process's cumulative CPU time (ps), so a 1 s sample has
// 1 % resolution. A child that starts and exits between two samples (a short ssh read) isn't
// counted; the main process and the WebKit helpers live all through and are. "Whole app" is the main process, its descendants (ssh), and every process macOS
// counts as its responsibility (the WebKit content, networking and GPU helpers).
import { dlopen, FFIType } from "bun:ffi";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync, mkdirSync } from "node:fs";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { measureBundle } from "../bundle-size.mjs";

const { values: opt } = parseArgs({
  options: {
    app: { type: "string" },
    demo: { type: "boolean", default: false },
    inventory: { type: "string" },
    "account-kind": { type: "string", default: "user" },
    phases: { type: "string", default: "launch,refresh,idle,bundle" },
    runs: { type: "string", default: "5" },
    "idle-runs": { type: "string", default: "3" },
    idle: { type: "string", default: "120" },
    cadence: { type: "string", default: "200" },
    checkout: { type: "string", default: resolve(import.meta.dir, "../..") },
    out: { type: "string" },
  },
});
const phases = new Set(opt.phases.split(","));
const runs = Number(opt.runs);
const idleRuns = Math.min(Number(opt["idle-runs"]), runs);
const idleSecs = Number(opt.idle);
const cadenceSecs = Number(opt.cadence);
if (!opt.app && [...phases].some((p) => p !== "bundle")) fail("--app is required");
if (!opt.demo && !opt.inventory && [...phases].some((p) => p !== "bundle")) fail("pass --demo or --inventory");
const APP = opt.app ? resolve(opt.app) : "";
const EXE = join(APP, "Contents/MacOS/runner-dashboard");
const CONFIG_DIR = "Library/Application Support/dev.runnerdashboard.app";

function fail(message: string): never {
  console.error(`measure.ts: ${message}`);
  process.exit(2);
}

const libc = dlopen("/usr/lib/libSystem.B.dylib", {
  responsibility_get_pid_responsible_for_pid: { args: [FFIType.i32], returns: FFIType.i32 },
});
const responsibleFor = (pid: number) => libc.symbols.responsibility_get_pid_responsible_for_pid(pid);

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const seconds = (ms: number) => Math.round(ms) / 1000;

// ---- one app instance ---------------------------------------------------------------------

interface Instance {
  pid: number;
  home: string;
  api: string;
  t0: number;
  apiUp: number;
}

function appConfig(): object {
  if (opt.demo) return { demoMode: true, localApi: true };
  const inventory = Bun.TOML.parse(readFileSync(opt.inventory!, "utf8")) as {
    organization: { name: string };
    repositories?: string[];
  };
  if (!inventory.repositories?.length) fail("the inventory needs a `repositories` list; the GitHub reads time those repositories");
  return {
    demoMode: false,
    localApi: true,
    inventoryPath: resolve(opt.inventory!),
    orgs: [
      {
        login: inventory.organization.name,
        apiBase: "https://api.github.com",
        repoScope: { kind: "selected", repos: inventory.repositories ?? [] },
        addedAt: new Date().toISOString(),
        auth: "ghCli",
        kind: opt["account-kind"],
      },
    ],
  };
}

async function launch(): Promise<Instance> {
  const running = buildPids();
  if (running.length) fail(`this build already runs (pid ${running.join(", ")}); quit it first`);
  const home = mkdtempSync(join(tmpdir(), "rd-perf-"));
  mkdirSync(join(home, CONFIG_DIR), { recursive: true });
  writeFileSync(join(home, CONFIG_DIR, "config.json"), JSON.stringify(appConfig()));
  const env = {
    HOME: home,
    GH_CONFIG_DIR: process.env.GH_CONFIG_DIR ?? join(homedir(), ".config/gh"),
    RUNNER_DASHBOARD_API_PORT: "0",
  };
  // Launch through LaunchServices, as the Dock and Finder do, so the app gets a GUI app's
  // environment and macOS counts its WebKit helpers as its own.
  const t0 = performance.now();
  // The app's own log file is this instance's identity: only it holds the file open.
  const log = join(home, "app.log");
  const opened = Bun.spawnSync([
    "open", "-n", "-F", "-a", APP, "--stdout", log, "--stderr", log,
    ...Object.entries(env).flatMap(([k, v]) => ["--env", `${k}=${v}`]),
  ]);
  if (opened.exitCode !== 0) fail(`open failed: ${opened.stderr.toString()}`);
  const discovery = join(home, CONFIG_DIR, "local-api.json");
  let api = "";
  let pid = 0;
  while (!api) {
    if (performance.now() - t0 > 30_000) {
      // The app this run opened is the one holding this run's log file.
      const holders = Bun.spawnSync(["lsof", "-t", log]).stdout.toString().split("\n").filter(Boolean).map(Number);
      const ours = buildPids().filter((pid) => holders.includes(pid));
      for (const pid of ours) process.kill(pid, "SIGTERM");
      rmSync(home, { recursive: true, force: true });
      fail(`the local API did not start within 30 s; stopped pid ${ours.join(", ") || "none found"} and removed its HOME`);
    }
    if (existsSync(discovery)) {
      try {
        const found = JSON.parse(readFileSync(discovery, "utf8")) as { url: string; pid: number };
        if ((await fetch(`${found.url}/`)).ok) ({ url: api, pid } = found);
      } catch {
        // Written but not yet answering, or half written: look again.
      }
    }
    if (!api) await sleep(10);
  }
  return { pid, home, api, t0, apiUp: performance.now() - t0 };
}

/** Processes running this build's executable, matched by exact path. */
function buildPids(): number[] {
  return [...psTable().values()].filter((p) => p.comm === EXE).map((p) => p.pid);
}

async function quit(app: Instance) {
  const helpers = processTree(app.pid).filter((p) => p !== app.pid);
  process.kill(app.pid, "SIGTERM");
  for (let i = 0; i < 100 && alive(app.pid); i++) await sleep(100);
  if (alive(app.pid)) fail(`pid ${app.pid} did not quit`);
  // WebKit helpers exit with their host; wait so the next launch starts clean.
  for (let i = 0; i < 100 && helpers.some(alive); i++) await sleep(100);
  rmSync(app.home, { recursive: true, force: true });
}

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

async function get<T>(app: Instance, path: string): Promise<{ body: T; bytes: number }> {
  const res = await fetch(`${app.api}${path}`);
  if (!res.ok) throw new Error(`GET ${path}: HTTP ${res.status}`);
  const text = await res.text();
  return { body: JSON.parse(text) as T, bytes: text.length };
}

// Only the fields this harness reads (src/bindings/FleetView.ts).
interface Fleet {
  revision: string;
  tailnet: { asOf: string | null };
  machines: { id: string; connection: { kind: string; checkedAt?: string } }[];
  orgs: { runnersAsOf: string | null; jobsAsOf: string | null; jobsTruncated: boolean }[];
}

// ---- phases -------------------------------------------------------------------------------

type Milestones = Record<"apiUp" | "tailnet" | "firstMachine" | "runners" | "jobs" | "allMachines", number | null>;

async function firstData(app: Instance): Promise<Milestones & { machines: number; fleetBytes: number }> {
  const m: Milestones = { apiUp: app.apiUp, tailnet: null, firstMachine: null, runners: null, jobs: null, allMachines: null };
  let machines = 0;
  let fleetBytes = 0;
  const deadline = app.t0 + 90_000;
  while (performance.now() < deadline) {
    const { body: f, bytes } = await get<Fleet>(app, "/v1/fleet");
    const at = performance.now() - app.t0;
    fleetBytes = bytes;
    machines = f.machines.length;
    const connected = f.machines.filter((x) => x.connection.kind === "connected").length;
    m.tailnet ??= f.tailnet.asOf ? at : null;
    m.firstMachine ??= connected > 0 ? at : null;
    m.runners ??= f.orgs.some((o) => o.runnersAsOf) ? at : null;
    // A scan that couldn't read every repository isn't the time to all jobs.
    m.jobs ??= f.orgs.some((o) => o.jobsAsOf && !o.jobsTruncated) ? at : null;
    m.allMachines ??= machines > 0 && connected === machines ? at : null;
    // Demo data is complete at once, and some of its machines are offline by design.
    if (opt.demo || Object.values(m).every((v) => v !== null)) break;
    await sleep(50);
  }
  return { ...m, machines, fleetBytes };
}

/** One manual refresh, and when each source's read finished, in seconds after the request. */
async function refresh(app: Instance) {
  const t = performance.now();
  const wall = Date.now();
  const res = await fetch(`${app.api}/v1/checks`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ kind: "refresh" }),
  });
  if (res.status !== 202) throw new Error(`POST /v1/checks: HTTP ${res.status} ${await res.text()}`);
  const id = ((await res.json()) as { check: { id: string } }).check.id;
  for (;;) {
    const { body } = await get<{ check: { status: string; result?: { errors?: unknown[] } } }>(app, `/v1/checks/${id}`);
    if (body.check.status === "completed" || body.check.status === "failed") {
      const secs = seconds(performance.now() - t);
      const { body: f } = await get<Fleet>(app, "/v1/fleet");
      // A source whose last good read predates the request didn't finish one: no time for it.
      const after = (iso: string | null | undefined) => {
        const at = iso ? seconds(Date.parse(iso) - wall) : -1;
        return at >= 0 ? at : null;
      };
      const checked = f.machines.map((m) => after(m.connection.checkedAt)).filter((x): x is number => x !== null);
      const sources = {
        tailnet: after(f.tailnet.asOf),
        machines: checked.length ? Math.max(...checked) : null,
        runners: after(f.orgs[0]?.runnersAsOf),
        jobs: f.orgs[0]?.jobsTruncated ? null : after(f.orgs[0]?.jobsAsOf),
      };
      return { secs, status: body.check.status, errors: body.check.result?.errors?.length ?? 0, sources };
    }
    await sleep(25);
  }
}

/** The app's processes: the main one, its descendants, and every process it is responsible for. */
function processTree(pid: number, table = psTable()): number[] {
  const set = new Set([pid]);
  for (let grew = true; grew; ) {
    grew = false;
    for (const p of table.values()) {
      if (!set.has(p.pid) && (set.has(p.ppid) || responsibleFor(p.pid) === pid)) {
        set.add(p.pid);
        grew = true;
      }
    }
  }
  return [...set];
}

interface Ps {
  pid: number;
  ppid: number;
  cpuSecs: number;
  rssKib: number;
  comm: string;
}

function psTable(): Map<number, Ps> {
  const out = Bun.spawnSync(["ps", "-A", "-o", "pid=,ppid=,time=,rss=,comm="]).stdout.toString();
  const table = new Map<number, Ps>();
  for (const line of out.split("\n")) {
    const m = line.trim().match(/^(\d+)\s+(\d+)\s+(\S+)\s+(\d+)\s+(.*)$/);
    if (!m) continue;
    // ps time is [[dd-]hh:]mm:ss.cc
    const cpuSecs = m[3].split(/[-:]/).reduce((acc, part) => acc * 60 + Number(part), 0);
    table.set(Number(m[1]), { pid: Number(m[1]), ppid: Number(m[2]), cpuSecs, rssKib: Number(m[4]), comm: m[5] });
  }
  return table;
}

interface Load {
  cpuMean: number;
  cpuMax: number;
  rssMeanMiB: number;
  rssMaxMiB: number;
}

async function idle(app: Instance) {
  const main: { cpu: number; rss: number }[] = [];
  const whole: { cpu: number; rss: number }[] = [];
  const members = new Map<string, number>();
  const cpuBy = new Map<string, number>();
  let prev = psTable();
  let prevAt = performance.now();
  const end = prevAt + idleSecs * 1000;
  while (performance.now() < end) {
    await sleep(1000);
    const table = psTable();
    const at = performance.now();
    const wall = (at - prevAt) / 1000;
    const pids = processTree(app.pid, table);
    let cpu = 0;
    let rss = 0;
    for (const pid of pids) {
      const now = table.get(pid);
      if (!now) continue;
      // A process the last sample didn't see started since then, so all its CPU time is new.
      const before = prev.get(pid)?.cpuSecs ?? 0;
      const share = (100 * Math.max(0, now.cpuSecs - before)) / wall;
      cpu += share;
      rss += now.rssKib;
      const name = now.comm.split("/").pop()!;
      members.set(name, (members.get(name) ?? 0) + 1);
      cpuBy.set(name, (cpuBy.get(name) ?? 0) + share);
      if (pid === app.pid) main.push({ cpu: share, rss: now.rssKib });
    }
    whole.push({ cpu, rss });
    prev = table;
    prevAt = at;
  }
  const summarize = (s: { cpu: number; rss: number }[]): Load => ({
    cpuMean: mean(s.map((x) => x.cpu)),
    cpuMax: Math.max(...s.map((x) => x.cpu)),
    rssMeanMiB: mean(s.map((x) => x.rss)) / 1024,
    rssMaxMiB: Math.max(...s.map((x) => x.rss)) / 1024,
  });
  const samples = whole.length;
  const processes = Object.fromEntries([...members].map(([name, n]) => [name, Math.round((10 * n) / samples) / 10]));
  const cpuByProcess = Object.fromEntries([...cpuBy].map(([name, total]) => [name, Math.round((100 * total) / samples) / 100]));
  return { main: summarize(main), whole: summarize(whole), samples, processes, cpuByProcess };
}

/** How often each source's observation time moves, read once a second. */
async function cadence(app: Instance) {
  const seen: Record<string, string[]> = { tailnet: [], runners: [], jobs: [], machines: [] };
  const machineFirst = new Map<string, string>();
  const end = performance.now() + cadenceSecs * 1000;
  let revisions = 0;
  let lastRevision = "";
  while (performance.now() < end) {
    const { body: f } = await get<Fleet>(app, "/v1/fleet");
    const push = (key: string, value: string | null | undefined) => {
      if (value && seen[key].at(-1) !== value) seen[key].push(value);
    };
    push("tailnet", f.tailnet.asOf);
    push("runners", f.orgs[0]?.runnersAsOf);
    push("jobs", f.orgs[0]?.jobsAsOf);
    const first = f.machines[0];
    if (first?.connection.checkedAt) {
      machineFirst.set(first.id, first.connection.checkedAt);
      push("machines", first.connection.checkedAt);
    }
    if (f.revision !== lastRevision) revisions++;
    lastRevision = f.revision;
    await sleep(1000);
  }
  const gaps = Object.fromEntries(
    Object.entries(seen).map(([k, times]) => {
      const t = times.map((x) => Date.parse(x));
      const d = t.slice(1).map((x, i) => (x - t[i]) / 1000);
      return [k, d.length ? { medianSecs: median(d), samples: d.length } : null];
    }),
  );
  return { gaps, revisionChangesPerMinute: (60 * revisions) / cadenceSecs };
}

function bundle(checkout: string) {
  const du = (path: string) => Number(Bun.spawnSync(["du", "-sk", path]).stdout.toString().split("\t")[0]) * 1024;
  return {
    ...measureBundle(join(checkout, "dist")),
    app: APP && existsSync(APP) ? du(APP) : null,
    binary: APP && existsSync(EXE) ? statSync(EXE).size : null,
  };
}

// ---- stats and report ---------------------------------------------------------------------

function mean(xs: number[]): number {
  return xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : NaN;
}
function median(xs: number[]): number {
  const s = [...xs].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
}
function spread(xs: (number | null)[], digits = 2): string {
  const v = xs.filter((x): x is number => x !== null && Number.isFinite(x));
  if (!v.length) return "n/a";
  const missing = xs.length - v.length;
  const f = (x: number) => x.toFixed(digits);
  return `${f(median(v))} (${f(Math.min(...v))}–${f(Math.max(...v))}, n=${v.length}${missing ? `, ${missing} missing` : ""})`;
}

const report: Record<string, unknown> = { app: APP, mode: opt.demo ? "demo" : "live", startedAt: new Date().toISOString(), runs: [] as unknown[] };
const runsOut = report.runs as Record<string, unknown>[];

if ([...phases].some((p) => p !== "bundle")) {
  for (let i = 0; i < runs; i++) {
    const app = await launch();
    const run: Record<string, unknown> = {};
    try {
      if (phases.has("launch")) run.launch = await firstData(app);
      if (phases.has("refresh")) {
        // Let the launch's own checks finish first, as a user's later click would.
        await sleep(opt.demo ? 2000 : 10_000);
        run.refresh = opt.demo ? null : await refresh(app);
      }
      if (i < idleRuns && phases.has("idle")) {
        await sleep(5000);
        run.idle = await idle(app);
      }
      if (i === 0 && phases.has("cadence")) run.cadence = await cadence(app);
      run.history = (await get<{ events: unknown[] }>(app, "/v1/events?limit=200")).body.events.length;
    } finally {
      await quit(app);
    }
    runsOut.push(run);
    console.error(`run ${i + 1}/${runs}: ${JSON.stringify(run)}`);
  }
}
if (phases.has("bundle")) report.bundle = bundle(resolve(opt.checkout));

// Summary
const pick = <T>(f: (r: Record<string, any>) => T) => runsOut.map(f);
const lines: string[] = [`Runner Dashboard perf, ${report.mode} data, ${APP || opt.checkout}`, ""];
if (phases.has("launch")) {
  const ms = (k: string) => pick((r) => (r.launch?.[k] ?? null) as number | null).map((x) => (x === null ? null : x / 1000));
  lines.push("Cold launch to (seconds, median (range, n)):");
  for (const k of ["apiUp", "tailnet", "firstMachine", "runners", "jobs", "allMachines"]) lines.push(`  ${k.padEnd(13)} ${spread(ms(k))}`);
  lines.push(`  /v1/fleet body ${spread(pick((r) => r.launch?.fleetBytes / 1024), 1)} KiB`);
}
if (phases.has("refresh") && !opt.demo) {
  lines.push(`Manual refresh (POST /v1/checks): ${spread(pick((r) => r.refresh?.secs ?? null))} s, statuses ${pick((r) => r.refresh?.status).join(",")}`);
  for (const k of ["tailnet", "machines", "runners", "jobs"]) lines.push(`  ${k.padEnd(9)} read done at ${spread(pick((r) => r.refresh?.sources?.[k] ?? null))} s`);
}
const idles = runsOut.filter((r) => r.idle).map((r) => r.idle as Awaited<ReturnType<typeof idle>>);
if (idles.length) {
  const row = (name: string, get: (x: Awaited<ReturnType<typeof idle>>) => Load) =>
    `  ${name.padEnd(6)} CPU mean ${spread(idles.map((x) => get(x).cpuMean))} %, max ${spread(idles.map((x) => get(x).cpuMax), 1)} %, RSS mean ${spread(idles.map((x) => get(x).rssMeanMiB), 0)} MiB, max ${spread(idles.map((x) => get(x).rssMaxMiB), 0)} MiB`;
  lines.push(`Idle ${idleSecs} s (percent of one core):`, row("main", (x) => x.main), row("whole", (x) => x.whole));
  lines.push(`  processes (mean count): ${JSON.stringify(idles[0].processes)}`);
  const names = Object.keys(idles[0].cpuByProcess);
  lines.push(`  mean CPU % by process: ${names.map((n) => `${n} ${spread(idles.map((x) => x.cpuByProcess[n] ?? 0))}`).join(", ")}`);
}
const cad = runsOut[0]?.cadence as Awaited<ReturnType<typeof cadence>> | undefined;
if (cad) lines.push(`Cadence (median seconds between observations): ${JSON.stringify(cad.gaps)}, revision changes per minute ${cad.revisionChangesPerMinute.toFixed(1)}`);
const b = report.bundle as ReturnType<typeof bundle> | undefined;
if (b) {
  const kib = (n: number) => (n / 1024).toFixed(1);
  lines.push(`Bundle: JS ${kib(b.js.raw)} KiB (gzip ${kib(b.js.gzip)}), CSS ${kib(b.css.raw)} KiB (gzip ${kib(b.css.gzip)})` +
    (b.app ? `, .app ${(b.app / 2 ** 20).toFixed(1)} MiB, binary ${((b.binary ?? 0) / 2 ** 20).toFixed(1)} MiB` : ""));
}
console.log(lines.join("\n"));
if (opt.out) writeFileSync(opt.out, JSON.stringify({ ...report, summary: lines }, null, 2));
