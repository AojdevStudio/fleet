import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import fc from "fast-check";
import { execFileSync } from "node:child_process";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { AppConfig } from "../../bindings/AppConfig";
import type { FleetProjectReadiness } from "../../bindings/FleetProjectReadiness";
import type { FleetProjects } from "../../bindings/FleetProjects";
import type { FleetProjectStep } from "../../bindings/FleetProjectStep";
import { previewProjects } from "../../lib/preview";
import { projectGroups, readinessLabel, setupCommand, STEP_TEXT } from "../../lib/projects";
import { ProjectsDetail } from "./Projects";

const live = { demoMode: false, inventoryPath: null, broker: null } as unknown as AppConfig;
const sourceOf = (c: AppConfig) => ({ demo: c.demoMode, inventory: c.inventoryPath, broker: c.broker });
const plain = (html: string) =>
  html.replace(/<[^>]+>/g, " ").replace(/&#x27;/g, "'").replace(/&quot;/g, '"').replace(/&amp;/g, "&").replace(/\s+/g, " ").trim();

/** The page under `now`, after a read that finished under `during`, and then perhaps a failed one. */
function html(shown?: FleetProjects, options: { now?: AppConfig; during?: AppConfig; failed?: boolean } = {}) {
  const { now = live, failed = false } = options;
  const during = options.during ?? now;
  const client = new QueryClient();
  client.setQueryData(["config"], now);
  const key = ["projects", sourceOf(during)];
  if (shown) client.setQueryData(key, shown);
  if (failed) {
    const query = client.getQueryCache().build(client, { queryKey: key });
    query.setState({ status: "error", error: new Error("permission denied"), errorUpdatedAt: Date.now() });
  }
  return renderToStaticMarkup(<QueryClientProvider client={client}><ProjectsDetail /></QueryClientProvider>);
}
const page = (...args: Parameters<typeof html>) => plain(html(...args));

const row = fc
  .record({
    repository: fc.constantFrom("github.com/acme/api", "github.com/acme/web"),
    machine: fc.stringMatching(/^[a-z]{3,8}-[0-9]{2}$/),
    blocked: fc.boolean(),
    steps: fc.uniqueArray(fc.constantFrom<FleetProjectStep>("clone", "fetchCommit", "addToT3")),
    explanation: fc.uniqueArray(fc.stringMatching(/^[A-Z][a-z]{4,12} [a-z]{4,12}\.$/), { maxLength: 3 }),
    commit: fc.option(fc.stringMatching(/^[0-9a-f]{40}$/)),
    dirty: fc.nat(3),
    models: fc.subarray(["codex/a", "claudeAgent/b"]),
  })
  .map((r): FleetProjectReadiness => {
    const blocked = r.blocked && r.explanation.length > 0;
    const steps = blocked ? [] : r.steps;
    return { ...r, blocked, steps, reasons: r.explanation.map(() => ({ kind: "busy" as const })), ready: steps.length === 0 && r.explanation.length === 0 };
  });
const rowsOf = fc.uniqueArray(row, { selector: (r) => `${r.repository} ${r.machine}`, minLength: 1, maxLength: 6 });
const read = (rows: FleetProjectReadiness[], path = "/fleet/inventory/projects.toml"): FleetProjects =>
  ({ state: "read", path, readAt: new Date().toISOString(), rows });
const LABELS = ["Ready", "Needs attention", "Needs setup", "Not ready"];

describe("Projects page", () => {
  it("shows every row once, with its own label, each reason and each missing step", () => {
    fc.assert(
      fc.property(rowsOf, (rows) => {
        const groups = projectGroups(rows);
        expect([...groups.flatMap((g) => g.rows)].sort(byKey)).toEqual([...rows].sort(byKey));
        const markup = html(read(rows));
        // Each row's own part of the page, up to the next row.
        const parts = new Map(markup.split("data-project-row=\"").slice(1).map((part) => [part.slice(0, part.indexOf("\"")), plain(`<${part}`)]));
        expect(parts.size).toBe(rows.length);
        for (const r of rows) {
          const text = parts.get(`${r.repository} ${r.machine}`)!;
          const label = r.ready ? "Ready" : r.blocked ? "Needs attention" : r.explanation.length > 0 ? "Not ready" : "Needs setup";
          expect(text).toContain(`${r.machine} ${label}`);
          expect(readinessLabel(r).text).toBe(label);
          for (const reason of r.explanation) expect(text).toContain(reason);
          for (const step of r.steps) expect(text).toContain(STEP_TEXT[step]);
          expect(text.includes(setupCommand(r, "/fleet/inventory/projects.toml"))).toBe(r.steps.length > 0);
        }
        expect(plain(markup)).toContain("Last checked");
      }),
      { numRuns: 200 },
    );
  });

  it("never shows an answer for other settings", () => {
    const others: AppConfig[] = [
      { ...live, demoMode: true },
      { ...live, inventoryPath: "/other/fleet.toml" },
      { ...live, broker: { address: "https://broker.example.test", tokenFile: "/t" } },
    ];
    for (const other of others) {
      for (const [now, during] of [[live, other], [other, live]] as const) {
        const text = page(previewProjects(), { now, during });
        expect(text).toContain("Checking every machine");
        expect(text).not.toContain("acme");
      }
    }
  });

  it("says it is checking before the first read, and never shows an empty list as an answer", () => {
    const text = page();
    expect(text).toContain("Checking every machine");
    expect(text).not.toMatch(/ready|no project/i);
  });

  it("names the approval file when there is none, but not after a check that failed", () => {
    const missing: FleetProjects = { state: "notSetUp", path: "/fleet/inventory/projects.toml" };
    expect(page(missing)).toContain("/fleet/inventory/projects.toml");
    const failed = page(missing, { failed: true });
    expect(failed).toContain("permission denied");
    expect(failed).not.toContain("No projects are approved");
  });

  it("keeps the last rows after a failed check, and says they are older", () => {
    const text = page(previewProjects(), { failed: true });
    expect(text).toContain("The rows below are from the check before it.");
    expect(text).toContain("acme/api");
  });

  it("writes a command that a shell reads back as the same file, machine and repository", () => {
    fc.assert(
      fc.property(rowsOf, fc.string({ minLength: 1 }), fc.string({ minLength: 1 }), ([r], path, machine) => {
        fc.pre(!/[\0\r]/.test(path + machine));
        const command = setupCommand({ ...r!, machine }, path).replace(/^cargo run -q -p fleet --example projects -- apply/, "printf '%s\\0'");
        const words = execFileSync("/bin/sh", ["-c", command]).toString().split("\0").slice(0, -1);
        expect(words).toEqual(["--file", path, "--machine", machine, "--repository", r!.repository]);
      }),
      { numRuns: 60 },
    );
  });

  it("shows each kind of answer in the demo data", () => {
    const shown = previewProjects();
    if (shown.state !== "read") throw new Error("the demo has rows");
    expect(new Set(shown.rows.map((r) => readinessLabel(r).text))).toEqual(new Set(LABELS));
  });
});

function byKey(a: FleetProjectReadiness, b: FleetProjectReadiness) {
  return `${a.repository} ${a.machine}`.localeCompare(`${b.repository} ${b.machine}`);
}
