import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { QueuedJobView } from "../../bindings/QueuedJobView";
import { allRunners } from "../../lib/nav";
import { previewFleet } from "../../lib/preview";
import { JobBoard } from "./JobBoard";
import { jobBoard } from "../../lib/board";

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

  it("shows a job that waits in a full pool under Up next, with the pool's free places", () => {
    const view = previewFleet();
    const lost = view.queue.jobs.find((q) => q.pool)!;
    view.queue.jobs = [{ ...lost, stuck: null, runnersKnown: false }];
    const html = board(view);
    expect(html).toContain("In central-linux, 1 of 2 places free");
    expect(html).toContain("Nothing is stuck.");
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

  it("preserves confirmed busy rows from one org while showing exact unknown count for another", () => {
    const view = structuredClone(previewFleet());
    let keptBusyName: string | null = null;
    let unknownCount = 0;
    for (const r of allRunners(view)) {
      if (!keptBusyName && r.activity.kind === "busy") {
        r.org = "org-a";
        keptBusyName = r.name;
      } else {
        r.org = "org-b";
        r.activity = { kind: "unknown" };
        unknownCount += 1;
      }
    }
    expect(keptBusyName).not.toBeNull();
    expect(unknownCount).toBeGreaterThan(0);
    const html = board(view);
    const runningStart = html.indexOf('aria-label="Running now"');
    const upNextStart = html.indexOf('aria-label="Up next"');
    expect(runningStart).toBeGreaterThan(-1);
    expect(upNextStart).toBeGreaterThan(runningStart);
    const runningSection = html.slice(runningStart, upNextStart);
    expect(runningSection).toContain(keptBusyName!);
    expect(html).toContain(`1 of ${view.summary.runners} runners working · 0 idle · ${unknownCount} unknown`);
    expect(html).not.toContain("No runner is working right now.");
  });

  it("offers Send to T3 on each stuck job only", () => {
    const view = previewFleet();
    const html = board(view);
    expect(html.split(">Send to T3</button>").length - 1).toBe(jobBoard(view).stuck.length);
  });

  it("shows no priority note when no job has a Prioritize toggle", () => {
    const view = structuredClone(previewFleet());
    const [first] = view.queue.jobs;
    first.job.pullRequest = { kind: "unknown", reason: "Couldn't read acme-demo/web's open pull requests." };
    view.queue.jobs = [first];
    for (const r of allRunners(view)) r.currentJob = null;
    const html = board(view);
    expect(html).toContain("Priority unknown");
    expect(html).not.toContain("Prioritize adds the fleet-priority label");
  });

  it("shows a Prioritize toggle only on jobs from a pull request, pressed when it has the label", () => {
    const view = structuredClone(previewFleet());
    const [first, second, third, fourth] = view.queue.jobs;
    first.job.pullRequest = { kind: "open", number: 482, prioritized: true };
    second.job.pullRequest = { kind: "open", number: 311, prioritized: false };
    third.job.pullRequest = { kind: "none" };
    fourth.job.pullRequest = { kind: "unknown", reason: "Couldn't read acme-demo/web's open pull requests." };
    view.queue.jobs = [first, second, third, fourth];
    for (const r of allRunners(view)) r.currentJob = null;
    const html = board(view);
    expect(html.match(/aria-pressed="true"[^>]*>.*?Prioritized</g)).toHaveLength(1);
    expect(html.match(/aria-pressed="false"[^>]*>.*?Prioritize</g)).toHaveLength(1);
    expect(html).toContain("Priority unknown");
    expect(html).toContain("On the shared runner-up pools, its jobs then go ahead of other repositories&#x27; jobs. It takes up to a minute to count.");
    expect(html).toContain("Among one repository&#x27;s jobs, and on per-repository runners, GitHub still picks the order.");
    expect(html.match(/aria-pressed/g), "the preview can't write, so no toggle is enabled").toHaveLength(2);
    expect(html.match(/aria-pressed="(true|false)" title="[^"]*" disabled=""/g)).toHaveLength(2);
  });

  it("shows no toggle or note when no job comes from a pull request", () => {
    const view = structuredClone(previewFleet());
    for (const q of view.queue.jobs) q.job.pullRequest = { kind: "none" };
    for (const r of allRunners(view)) if (r.currentJob) r.currentJob.pullRequest = { kind: "none" };
    const html = board(view);
    expect(html).not.toContain("aria-pressed");
    expect(html).not.toContain("fleet-priority");
  });
});
