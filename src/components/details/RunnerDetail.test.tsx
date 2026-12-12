import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { previewFleet } from "../../lib/preview";
import { RunnerDetail } from "./RunnerDetail";

/** A runner-up pool runner on a linked place, as GitHub lists it: no labels and no ephemeral flag. */
function poolRunner(linked: boolean, githubLabels: string[] = [], poolsError: string | null = null) {
  const view = previewFleet();
  const place = view.pools!.places.find((p) => p.machineId !== null)!;
  if (!linked) place.machineId = null;
  place.pools = [...place.pools, "central-extra"];
  view.pools!.error = poolsError;
  const runner = { ...view.poolRunners[0]!, place: place.id, machineId: null, local: null, desired: null };
  runner.github = { ...runner.github!, labels: githubLabels, ephemeral: null };
  const machine = view.machines.find((m) => m.id === place.machineId);
  const html = renderToStaticMarkup(
    <QueryClientProvider client={new QueryClient()}><RunnerDetail runner={runner} view={view} /></QueryClientProvider>,
  );
  return { html, place, machine };
}

describe("pool runner pane", () => {
  it("shows what the data holds: the place's machine as a link, its pools, and one job per runner", () => {
    const { html, place, machine } = poolRunner(true);
    const installed = html.slice(html.indexOf(">Installed<"), html.indexOf(">Connected to GitHub<"));
    expect(installed).toMatch(new RegExp(`<button[^>]*>${machine!.displayName}</button>`));
    expect(html).not.toMatch(/Ephemeral<\/dt><dd[^>]*>—/);
    expect(html).toContain("One job per runner");
    for (const pool of place.pools) expect(html).toContain(`>${pool}<`);
  });

  it("says plainly why a place has no machine link", () => {
    const { html, place } = poolRunner(false);
    const installed = html.slice(html.indexOf(">Installed<"), html.indexOf(">Connected to GitHub<"));
    expect(installed).toContain(`Place ${place.id}: no fleet machine`);
  });

  it("never marks a place's other pools missing when GitHub lists the one pool the runner took", () => {
    const { html, place } = poolRunner(true, ["self-hosted", place0Pool()]);
    expect(html).not.toContain(">missing<");
    expect(html).toContain(`>${place.pools[0]}<`);
  });

  it("never says a place has no machine when the pools read that would link it failed", () => {
    const { html, place } = poolRunner(false, [], "ssh: connect timed out");
    const installed = html.slice(html.indexOf(">Installed<"), html.indexOf(">Connected to GitHub<"));
    expect(installed).not.toContain("no fleet machine");
    expect(installed).toContain(`Place ${place.id}: pools read failed`);
  });

  it("shows the place pools' age and that the latest pools read failed", () => {
    const { html } = poolRunner(true, [], "ssh: connect timed out");
    expect(html).toMatch(/pools as of (just now|\d+\w ago) · latest read failed/);
  });
});

/** The first pool of the demo's linked place. */
function place0Pool() {
  return previewFleet().pools!.places.find((p) => p.machineId !== null)!.pools[0]!;
}
