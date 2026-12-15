import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { previewFleet } from "../lib/preview";
import { Sidebar } from "./Sidebar";

function runnersHeader(html: string): string {
  const match = html.match(/<section[^>]*aria-label="Runners"[^>]*><button[^>]*>(.*?)<\/button>/);
  return match?.[1] ?? "";
}

describe("Sidebar Runners group badge", () => {
  it("counts only runner VMs on the top-level Runners header and keeps registration counts on subgroups", () => {
    const view = previewFleet();
    const html = renderToStaticMarkup(<Sidebar view={view} filtered={view} selection={{ kind: "overview" }} />);
    const header = runnersHeader(html);
    expect(header).toContain(">Runners<");
    expect(header).toContain(">1<");
    expect(header).not.toContain(">4<");
    expect(html).toContain("Central pools");
    expect(html).toContain("Not linked to a machine");
  });

  it("omits the Runners header count when only pool or unlinked registrations exist", () => {
    const view = previewFleet();
    const noRunnerVms = { ...view, machines: view.machines.filter((m) => m.kind !== "runner") };
    const html = renderToStaticMarkup(<Sidebar view={noRunnerVms} filtered={noRunnerVms} selection={{ kind: "overview" }} />);
    const header = runnersHeader(html);
    expect(header).toContain(">Runners<");
    expect(header).not.toMatch(/>[0-9]+</);
  });
});
