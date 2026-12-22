import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import fc from "fast-check";
import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { FleetBroker } from "../../bindings/FleetBroker";
import type { FleetView } from "../../bindings/FleetView";
import { boards, PLAIN_KINDS, STATES } from "../../lib/loadBalancing.arbitrary";
import { FINISHED_RULES, LB_TEXT, placeLabel, stateLabel, VERDICT_RULES, verdictLabel } from "../../lib/loadBalancingText";
import { previewFleet } from "../../lib/preview";
import { LoadBalancingDetail, MachineLoadLine } from "./LoadBalancing";

const base = previewFleet();
const viewWith = (broker: FleetBroker): FleetView => ({ ...base, broker });
const page = (broker: FleetBroker) =>
  renderToStaticMarkup(<QueryClientProvider client={new QueryClient()}><LoadBalancingDetail view={viewWith(broker)} /></QueryClientProvider>);
const text = (html: string) =>
  html.replace(/<[^>]+>/g, " ").replace(/&#x27;/g, "'").replace(/&quot;/g, '"').replace(/&amp;/g, "&").replace(/\s+/g, " ").trim();

/** Every string the table can produce: entries as they are, functions called with sample values. */
function strings(value: unknown): string[] {
  if (typeof value === "string") return [value];
  if (typeof value === "function") return [String(value(...Array.from({ length: value.length }, (_, i) => (i === 0 ? 2 : 3))))];
  if (value && typeof value === "object") return Object.values(value).flatMap(strings);
  return [];
}

const LABELS = [...STATES.map(stateLabel), verdictLabel({ kind: "free", slots: 2 }), ...PLAIN_KINDS.map((kind) => verdictLabel({ kind }))];

/**
 * Words that claim more than a board record proves: a child that ran or started, a health or
 * on/off state, open or free room outside a verdict, and the inventory word for a machine.
 */
const FREE = /\bfree\b/i;
const DISABLED = /\bdisabled\b/i;
const BALANCING = /\bbalancing\b/i;
const WENT_TO = /\bwent to\b/i;
const NEVER = [
  /\bran\b/i, /\brun(s|ning)?\b/i, /\bstart(s|ed|ing)?\b/i, /\blaunch/i, /\bplaced?\b/i, WENT_TO,
  /\bopen\b/i, FREE, /\bavailable\b/i, /\broom\b/i, DISABLED, /\boff\b/i, /^on$/i,
  /\bworking\b/i, /\bhealthy\b/i, BALANCING, /\bidle\b/i, /\bhosts?\b/i, /\bago\b/i, /—/, /;/,
];

describe("the text table", () => {
  it("holds every entry to the wording rule", () => {
    const { title, ...rest } = LB_TEXT;
    expect(title).toBe("Load balancing");
    const all = strings(rest);
    expect(all.length).toBeGreaterThan(25);
    for (const entry of all) for (const word of NEVER) expect(entry, entry).not.toMatch(word);
  });

  it("gives every request state and verdict kind one label, through a switch with no default", () => {
    expect(new Set(LABELS).size).toBe(LABELS.length);
    // A free verdict and a disabled one are recorded verdicts, so only they may say so.
    for (const label of LABELS.slice(STATES.length + 2)) for (const word of NEVER) expect(label, label).not.toMatch(word);
    for (const label of LABELS.slice(0, STATES.length)) for (const word of NEVER) expect(label, label).not.toMatch(word);
    const source = readFileSync("src/lib/loadBalancingText.ts", "utf8");
    for (const fn of ["stateLabel", "verdictLabel", "placeLabel"]) {
      const body = source.slice(source.indexOf(`export function ${fn}`)).split("\n}\n")[0];
      expect(body, fn).toContain("switch (");
      expect(body, fn).not.toMatch(/\bdefault\s*:/);
    }
  });
});

describe("the word before a request's machine", () => {
  it("says Went to only for finished, which only a child the caller reported on a held key reaches", () => {
    // A finished request carries the child the caller reported, so only its label may say so.
    expect(STATES.filter((state) => placeLabel(state) !== null)).toEqual(["finished"]);
    for (const state of STATES) if (state !== "finished") expect(placeLabel(state)).toBeNull();
    expect(placeLabel("finished")).toMatch(WENT_TO);
    const lines = readFileSync("crates/fleet-sched/src/core/threads.rs", "utf8").split("\n").map((l) => l.trim());
    expect(lines.filter((l) => l.includes("StoredState::Finished {") && l.includes("=> StoredState::Finished"))).toEqual([FINISHED_RULES.state]);
    const arm = lines.indexOf("if let Request::Finish { child, fence, .. } = request {");
    expect(arm).toBeGreaterThan(-1);
    const end = lines.indexOf("};", arm);
    expect(lines.slice(arm, end)).toContain(FINISHED_RULES.finish);
    // Every other state in that arm refuses the child.
    expect(lines.slice(arm, end).filter((l) => l.startsWith("StoredState::") && !l.includes("return Err("))).toEqual([
      FINISHED_RULES.finish,
      "StoredState::Finished { environment, child } => (environment, Some(child)),",
    ]);
  });
});

describe("the verdict labels", () => {
  it("each pair with the one broker rule that records that verdict", () => {
    const lines = readFileSync("crates/fleet-sched/src/core/threads.rs", "utf8").split("\n").map((l) => l.trim());
    for (const [kind, rule] of Object.entries(VERDICT_RULES)) {
      if (kind === "free") {
        expect(lines, kind).toContain(rule);
        continue;
      }
      const name = kind[0].toUpperCase() + kind.slice(1);
      const returns = lines.flatMap((l, i) => (l === `return Verdict::${name};` ? [i] : []));
      expect(returns, kind).toHaveLength(1);
      expect(lines[returns[0] - 1], kind).toBe(rule);
    }
  });
});

describe("no part of this view writes its own words", () => {
  /** Quoted text or JSX text with two words in a row, outside class names, imports and comments. */
  const prose = (source: string) =>
    source
      .replace(/\/\*[\s\S]*?\*\/|\/\/.*$/gm, "")
      .replace(/^import .*$/gm, "")
      .replace(/className=(?:"[^"]*"|\{`[^`]*`\})/g, "")
      // Two words in quotes, any capitalized literal (one word too), or any JSX text.
      .match(/"[A-Za-z][^"\n]*\s[A-Za-z][^"\n]*"|`[A-Za-z][^`\n]*\s[A-Za-z][^`\n]*`|["'`][A-Z][^"'`\n]*["'`]|>\s*[A-Za-z][^<>{}\n]*</g)
      // A class list is lowercase tokens with a dash or bracket, never prose.
      ?.filter((s) => !(/^["`][a-z0-9:\-[\]/.%()_ ]+["`]$/.test(s) && /[-[]/.test(s))) ?? [];
  const section = (file: string, start: string, end: string) => {
    const source = readFileSync(file, "utf8");
    const from = source.indexOf(start);
    expect(from, `${file}: ${start}`).toBeGreaterThan(-1);
    return source.slice(from, source.indexOf(end, from + start.length));
  };

  it("takes every string from the table", () => {
    const sources = {
      view: readFileSync("src/components/details/LoadBalancing.tsx", "utf8"),
      model: readFileSync("src/lib/loadBalancing.ts", "utf8"),
      sidebar: section("src/components/Sidebar.tsx", 'kind: "load-balancing"', "\n"),
      breadcrumb: section("src/components/DetailPane.tsx", 'selection.kind === "load-balancing"', "\n"),
      settings: readFileSync("src/settings/BrokerSetting.tsx", "utf8"),
    };
    for (const [name, source] of Object.entries(sources)) expect(prose(source), name).toEqual([]);
  });
});

describe("the read status", () => {
  const ADDRESS = "https://fleet.example.com";
  const demo = base.broker;
  if (demo.state !== "current") throw new Error(`the demo board is ${demo.state}`);

  it("shows the inline setup form and Fix with agent when no address is set, and shows no board", () => {
    const html = page({ state: "notConfigured" });
    const shown = text(html);
    expect(shown).toContain(LB_TEXT.status.notConfigured);
    expect(shown).toContain(LB_TEXT.setup.heading);
    expect(shown).toContain(LB_TEXT.setup.intro);
    expect(html).toContain(`aria-label="${LB_TEXT.settings.addressLabel}"`);
    expect(html).toContain(`aria-label="${LB_TEXT.settings.tokenLabel}"`);
    expect(shown).toContain(LB_TEXT.settings.save);
    expect(shown).toContain(LB_TEXT.settings.fixWithAgent);
    for (const name of ["Requests", "Slots", "Shared limits"]) expect(html).not.toContain(`data-section="${name}"`);
    expect(html).not.toContain(`>${LB_TEXT.status.tryAgain}<`);
  });

  it("offers Try again only after a failed read, disabled outside the desktop app", () => {
    const failed = (last: Extract<FleetBroker, { state: "failed" }>["last"]): FleetBroker =>
      ({ state: "failed", address: ADDRESS, error: "The Fleet service answered HTTP 500.", failedAt: "2026-10-03T12:30:00Z", last });
    const all: FleetBroker[] = [{ state: "notConfigured" }, { state: "checking", address: ADDRESS }, demo, failed(demo.read), failed(null)];
    for (const broker of all) {
      const button = page(broker).match(new RegExp(`<button[^>]*>${LB_TEXT.status.tryAgain}</button>`));
      expect(button !== null, broker.state).toBe(broker.state === "failed");
      if (button) expect(button[0]).toContain("disabled");
    }
  });

  it("shows no board while checking", () => {
    const html = page({ state: "checking", address: ADDRESS });
    expect(text(html)).toContain(LB_TEXT.status.checking(ADDRESS));
    expect(html).not.toContain('data-section="Requests"');
    expect(html).not.toContain('data-section="Slots"');
  });

  it("shows a failed read's sentence and time, then the last good board with its own read time", () => {
    const error = "The Fleet service answered HTTP 500.";
    const failedAt = "2026-10-03T12:30:00Z";
    const html = page({ state: "failed", address: ADDRESS, error, failedAt, last: demo.read });
    const shown = text(html);
    const readAt = new Date(demo.read.readAt).toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit" });
    const failed = new Date(failedAt).toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit" });
    expect(shown).toContain(LB_TEXT.status.failed(ADDRESS, failed));
    expect(shown).toContain(error);
    expect(shown).toContain(LB_TEXT.status.lastBoard(readAt));
    // Each section of the stale board carries its read time.
    for (const name of ["Requests", "Slots"]) {
      const at = html.indexOf(`data-section="${name}"`);
      expect(at, name).toBeGreaterThan(-1);
      expect(text(html.slice(at, html.indexOf("</h2>", at) + 400)), name).toContain(LB_TEXT.readAt(readAt));
    }

    const none = page({ state: "failed", address: ADDRESS, error, failedAt, last: null });
    expect(text(none)).toContain(LB_TEXT.status.noLastBoard);
    expect(none).not.toContain('data-section="Requests"');
  });

  it("shows a machine's line only from a board, with the read time when the board is stale", () => {
    const studio = base.machines.find((m) => m.desired?.host.t3Environment === "env-studio");
    const unmapped = base.machines.find((m) => !m.desired?.host.t3Environment);
    if (!studio || !unmapped) throw new Error("the demo has no mapped or no unmapped machine");
    const line = (broker: FleetBroker, machine = studio) => text(renderToStaticMarkup(<MachineLoadLine machine={machine} broker={broker} />));
    expect(line(demo)).toBe(`${LB_TEXT.title} ${LB_TEXT.slots.held(1, 3)}`);
    expect(renderToStaticMarkup(<MachineLoadLine machine={studio} broker={demo} />)).toMatch(/^<button[^>]*data-machine-load/);
    expect(line(demo, unmapped)).toBe("");
    expect(line({ state: "checking", address: ADDRESS })).toBe("");
    expect(line({ state: "failed", address: ADDRESS, error: "x", failedAt: demo.read.readAt, last: demo.read })).toContain(LB_TEXT.readAt(""));
  });
});

describe("the page, over any board", () => {
  it("renders every request's project and model whole, and an age only for a decision not after the read", () => {
    fc.assert(fc.property(boards, (b) => {
      const html = page({ state: "current", address: "https://fleet.example.com", read: { readAt: "2026-10-03T12:00:00Z", board: b } });
      for (const r of b.requests) {
        expect(html).toContain(`>${r.project}<`);
        expect(html).toContain(`>${r.model}<`);
        // No demo host names these IDs, so each shows whole, and nothing on the page cuts text short.
        for (const id of Object.keys(r.verdicts)) expect(html).toContain(`>${id}<`);
      }
      expect(html).not.toMatch(/class="[^"]*\btruncate\b/);
      const aged = b.requests.filter((r) => r.decidedMs <= b.nowMs).length;
      expect(text(html).split(" before the read").length - 1).toBe(aged);
      // Went to shows once per finished request that names its machine, and nowhere else.
      const finished = b.requests.filter((r) => r.state === "finished" && r.environment !== null).length;
      expect(text(html).split(placeLabel("finished") ?? "").length - 1).toBe(finished);
      // Each policy entry shows its shared limit once.
      expect(html.split("data-shared=").length - 1).toBe(Object.keys(b.policy.hosts).length);
      // The title says Load balancing, and a free or disabled verdict is shown as recorded.
      const shown = text(html).replace(/https?:\/\/\S+/g, "").replaceAll(placeLabel("finished") ?? "", "");
      for (const word of NEVER.filter((w) => w !== FREE && w !== DISABLED && w !== BALANCING)) expect(shown).not.toMatch(word);
    }), { numRuns: 300 });
  });
});
