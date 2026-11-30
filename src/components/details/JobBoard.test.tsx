import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { QueuedJobView } from "../../bindings/QueuedJobView";
import { allRunners } from "../../lib/nav";
import { previewFleet } from "../../lib/preview";
import { JobBoard } from "./JobBoard";

function board(view: ReturnType<typeof previewFleet>): string {
  return renderToStaticMarkup(<QueryClientProvider client={new QueryClient()}><JobBoard view={view} /></QueryClientProvider>);
}

function copies(job: QueuedJobView, n: number): QueuedJobView[] {
  return Array.from({ length: n }, (_, i) => ({ ...job, job: { ...job.job, id: job.job.id * 100 + i, name: `${job.job.name}-${i}` } }));
}

describe("job board", () => {
  it("renders every queued job in a bounded column that scrolls", () => {
    const view = previewFleet();
    const waiting = view.queue.jobs.find((q) => !q.stuck)!;
    const stuck = view.queue.jobs.find((q) => q.stuck)!;
    view.queue.jobs = [...copies(waiting, 7), ...copies(stuck, 7)];
    const html = board(view);
    for (const q of view.queue.jobs) expect(html).toContain(`${q.job.name}`);
    expect(html.split(stuck.stuck!.detail).length - 1).toBe(7);
    for (const title of ["Running now", "Up next", "Stuck"]) {
      expect(html).toMatch(new RegExp(`<div role="region" aria-label="${title}" tabindex="0" data-arrow-scroll="true" class="max-h-\\[360px\\][^"]*overflow-y-auto`));
    }
  });

  it("says current matching is unavailable without a current runner list", () => {
    const view = previewFleet();
    const waiting = view.queue.jobs.find((q) => !q.stuck)!;
    view.queue.jobs = [{ ...waiting, compatibleRunners: ["r1", "r2"], compatibleOnline: 2, compatibleIdle: 1, runnersKnown: false }];
    const html = board(view);
    expect(html).toContain("Current runner matching isn&#x27;t available.");
    expect(html).not.toContain("all working");
  });

  it("shows unavailable runner activity instead of idle when runners are unknown", () => {
    const view = structuredClone(previewFleet());
    view.queue.complete = true;
    for (const r of allRunners(view)) r.activity = { kind: "unknown" };
    const html = board(view);
    expect(html).toContain("Current runner activity isn&#x27;t available for all runners.");
    expect(html).not.toContain("No runner is working right now.");
    expect(html).toContain("unknown");
  });

  it("preserves confirmed busy rows while showing unknown runner count", () => {
    const view = structuredClone(previewFleet());
    let keptBusy = false;
    for (const r of allRunners(view)) {
      if (!keptBusy && r.activity.kind === "busy") {
        keptBusy = true;
      } else {
        r.activity = { kind: "unknown" };
      }
    }
    const html = board(view);
    expect(html).toContain("1 of ");
    expect(html).toContain("unknown");
    expect(html).not.toContain("No runner is working right now.");
  });
});
