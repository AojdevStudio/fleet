import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { FleetChecks } from "../../bindings/FleetChecks";
import type { FleetView } from "../../bindings/FleetView";
import { previewChecks, previewFleet, previewProjects } from "../../lib/preview";
import { TopBar } from "../TopBar";
import { Overview } from "./Overview";

function render(view: FleetView, checks?: FleetChecks, withProjects = false): string {
  const client = new QueryClient();
  if (checks) client.setQueryData(["checks", view.settingsRevision], checks);
  if (withProjects) client.setQueryData(["projects", view.settingsRevision], previewProjects());
  return renderToStaticMarkup(<QueryClientProvider client={client}><Overview view={view} /></QueryClientProvider>);
}

/** The states a machine's card shows: health, then configuration. */
function states(html: string, machine: string): string[] {
  const card = html.split("<article").find((part) => part.includes(`data-machine="${machine}"`)) ?? "";
  return [...card.matchAll(/data-state="(\w+)"/g)].map((m) => m[1]!);
}

describe("Overview", () => {
  it("shows every state of the demo answer on its own machine", async () => {
    const html = render(previewFleet(), await previewChecks());
    expect(Object.fromEntries(["studio", "mac-mini-02", "dev-laptop", "pve-01", "dev-box", "mac-mini-03", "win-builder", "spare-laptop", "storage-01"].map((m) => [m, states(html, m)]))).toEqual({
      studio: ["clean", "clean"],
      "mac-mini-02": ["found", "partlyRead"],
      "dev-laptop": ["clean", "found"],
      "pve-01": ["unknown", "partlyRead"],
      "dev-box": ["stale", "stale"],
      "mac-mini-03": ["denied", "denied"],
      "win-builder": ["unavailable", "unavailable"],
      "spare-laptop": ["clean", "partlyRead"],
      "storage-01": ["missing", "missing"],
    });
    expect(html).toContain("this account cannot read the system journal");
  });

  it("shows every machine as missing, and where to save the answer, when none is saved", () => {
    const view = previewFleet();
    const html = render(view, { state: "missing", path: "/fake/fleet-read.json" });
    expect(html).toContain("/fake/fleet-read.json");
    for (const m of view.machines) expect(states(html, m.displayName)).toEqual(["missing", "missing"]);
    expect(html).not.toContain(">Healthy<");
  });

  it("calls placement and projects unknown until they are read", () => {
    const view = previewFleet();
    const html = render({ ...view, broker: { state: "notConfigured" } });
    expect(html).toContain("placement is unknown");
    expect(html).toContain("readiness is unknown");
    expect(render(view, undefined, true)).toMatch(/\d of \d ready/);
  });

  it("gives no queue count that was never read", () => {
    const view = previewFleet();
    const queue = { ...view.queue, jobs: [], complete: false, asOf: null };
    const html = render({ ...view, queue, summary: { ...view.summary, queuedJobs: 0 } });
    expect(html).toContain("Queue not read");
    // With no GitHub account nothing is missing, so the queue counts as complete, and still nobody read one.
    const noAccount = render({ ...view, orgs: [], queue: { ...queue, complete: true }, summary: { ...view.summary, queuedJobs: 0 } });
    for (const page of [html, noAccount]) expect(page).not.toContain("0 queued jobs");
  });

  it("shows a saved answer even when nothing else is set up", async () => {
    const bare: FleetView = { ...previewFleet(), source: "live", orgs: [], machines: [] };
    expect(states(render(bare, await previewChecks()), "studio")).toEqual(["clean", "clean"]);
    expect(render(bare, { state: "missing", path: "/fake" })).toContain("Add a GitHub organization");
  });

  it("says that rows beside a failed project check are older", async () => {
    const view = previewFleet();
    const client = new QueryClient();
    const key = ["projects", view.settingsRevision];
    const page = () => renderToStaticMarkup(<QueryClientProvider client={client}><Overview view={view} /></QueryClientProvider>);
    const fail = () => client.fetchQuery({ queryKey: key, queryFn: () => Promise.reject(new Error("no answer")), retry: false, staleTime: 0 }).catch(() => {});
    client.setQueryData(key, previewProjects());
    await fail();
    expect(page()).toContain("from the last check that worked");
    client.setQueryData(key, { state: "notSetUp", path: "/fake" });
    await fail();
    expect(page()).toContain("no answer");
    expect(page()).not.toContain("No projects are approved yet");
  });
});

describe("the live dot", () => {
  const bar = (view: FleetView) =>
    renderToStaticMarkup(<QueryClientProvider client={new QueryClient()}><TopBar view={{ ...view, source: "live" }} selection={{ kind: "overview" }} /></QueryClientProvider>);

  it("is green only when every source was read, and names no update before the first read", () => {
    const view = previewFleet();
    expect(bar(view)).toContain("background:var(--ok)");
    const unread = { ...view, orgs: [], pools: null, tailnet: { ...view.tailnet, asOf: null, error: null } };
    const html = bar(unread);
    expect(html).toContain("1 not read yet");
    expect(html).not.toContain("var(--ok)");
    expect(html).not.toContain("Updated");
  });
});
