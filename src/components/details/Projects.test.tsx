import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import fc from "fast-check";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { FleetProjectReadiness } from "../../bindings/FleetProjectReadiness";
import type { FleetProjects } from "../../bindings/FleetProjects";
import type { FleetProjectStep } from "../../bindings/FleetProjectStep";
import { previewProjects } from "../../lib/preview";
import { projectGroups, readinessLabel, setupCommand, STEP_TEXT } from "../../lib/projects";
import { ProjectsDetail } from "./Projects";

function page(shown?: FleetProjects) {
  const client = new QueryClient();
  if (shown) client.setQueryData(["projects"], shown);
  const html = renderToStaticMarkup(<QueryClientProvider client={client}><ProjectsDetail /></QueryClientProvider>);
  return html.replace(/<[^>]+>/g, " ").replace(/&#x27;/g, "'").replace(/&amp;/g, "&").replace(/\s+/g, " ").trim();
}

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

describe("Projects page", () => {
  it("shows every row once, with each reason and each missing step, and calls only a ready row ready", () => {
    fc.assert(
      fc.property(fc.uniqueArray(row, { selector: (r) => `${r.repository} ${r.machine}`, minLength: 1, maxLength: 6 }), (rows) => {
        const groups = projectGroups(rows);
        expect([...groups.flatMap((g) => g.rows)].sort(byKey)).toEqual([...rows].sort(byKey));
        expect(groups.reduce((sum, g) => sum + g.ready, 0)).toBe(rows.filter((r) => r.ready).length);
        const text = page({ state: "read", readAt: new Date().toISOString(), rows });
        for (const r of rows) {
          expect(text).toContain(r.machine);
          expect(readinessLabel(r).text === "Ready").toBe(r.ready);
          for (const reason of r.explanation) expect(text).toContain(reason);
          for (const step of r.steps) expect(text).toContain(STEP_TEXT[step]);
          expect(text.includes(setupCommand(r))).toBe(r.steps.length > 0);
        }
        expect(text).toContain("Last checked");
      }),
      { numRuns: 200 },
    );
  });

  it("says it is checking before the first read, and never shows an empty list as an answer", () => {
    const text = page();
    expect(text).toContain("Checking every machine");
    expect(text).not.toMatch(/ready|no project/i);
  });

  it("names the approval file when there is none", () => {
    expect(page({ state: "notSetUp", path: "/fleet/inventory/projects.toml" })).toContain("/fleet/inventory/projects.toml");
  });

  it("shows each kind of answer in the demo data", () => {
    const shown = previewProjects();
    if (shown.state !== "read") throw new Error("the demo has rows");
    expect(new Set(shown.rows.map((r) => readinessLabel(r).text))).toEqual(new Set(["Ready", "Needs attention", "Needs setup", "Not in use"]));
  });
});

function byKey(a: FleetProjectReadiness, b: FleetProjectReadiness) {
  return `${a.repository} ${a.machine}`.localeCompare(`${b.repository} ${b.machine}`);
}
