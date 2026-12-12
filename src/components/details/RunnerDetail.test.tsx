import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { previewFleet } from "../../lib/preview";
import { RunnerDetail } from "./RunnerDetail";

/** A runner-up pool runner on a linked place, as GitHub lists it: no labels and no ephemeral flag. */
function poolRunner(linked: boolean) {
  const view = previewFleet();
  const place = view.pools!.places.find((p) => p.machineId !== null)!;
  if (!linked) place.machineId = null;
  const runner = { ...view.poolRunners[0]!, place: place.id, machineId: null, local: null, desired: null };
  runner.github = { ...runner.github!, labels: [], ephemeral: null };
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
    expect(installed).toContain(`Place ${place.id} isn&#x27;t linked to a fleet machine`);
  });
});
