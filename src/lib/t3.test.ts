import { beforeEach, describe, expect, it } from "vitest";
import type { T3Handoff } from "../bindings/T3Handoff";
import { jobBoard } from "./board";
import { findRunner } from "./nav";
import { previewFleet } from "./preview";
import { sendKey, stuckJobBrief, t3Title, useT3Sends } from "./t3";

const started: T3Handoff = { kind: "started", threadId: "thread-1", projectDir: "/projects/web" };
const sent = { kind: "sent", threadId: "thread-1" };

describe("stuck job brief", () => {
  it("names the job, its wait, its labels, the stuck reason, the matching runners and the ask", () => {
    const view = previewFleet();
    const q = jobBoard(view).stuck.find((q) => q.compatibleRunners.length > 0)!;
    const now = Date.parse(q.createdAt!) + (6 * 3600 + 5 * 60) * 1000;
    const brief = stuckJobBrief(view, q, now);
    for (const text of [q.job.repo, q.job.name, q.job.workflowName!, q.job.htmlUrl!, q.job.labels.join(", "), q.stuck!.detail, "Waited: 6h", "Find out why it is stuck and fix it"]) {
      expect(brief).toContain(text);
    }
    for (const key of q.compatibleRunners) {
      const name = findRunner(view, key)!.name;
      expect(brief).toMatch(new RegExp(`^- ${name}( on [^:]+)?: (busy|idle|offline|unknown)`, "m"));
    }
  });

  it("says no runner matches for this repository, without contradicting the stuck reason", () => {
    const view = previewFleet();
    for (const reason of ["noLabelMatch", "otherRepository"]) {
      const q = jobBoard(view).stuck.find((q) => q.stuck?.reason === reason)!;
      const brief = stuckJobBrief(view, q, Date.now());
      expect(brief).toContain(q.stuck!.detail);
      expect(brief).toContain("No runner matches this job's labels for this repository.");
    }
  });

  it("dates runner facts and the job scan apart from the send time", () => {
    const view = structuredClone(previewFleet());
    view.queue.complete = false;
    const q = jobBoard(view).stuck.find((q) => q.compatibleRunners.length > 0)!;
    const runner = findRunner(view, q.compatibleRunners[0])!;
    runner.github = { ...runner.github!, stale: true, asOf: "2026-12-01T00:00:00Z" };
    const brief = stuckJobBrief(view, q, Date.parse("2026-12-04T12:00:00Z"));
    expect(brief).toContain("at 2026-12-01T00:00:00Z (old data)");
    expect(brief).toContain(`Fleet's last job scan was at ${view.queue.asOf}, and it was partial.`);
    expect(brief).toContain("Fleet sent this brief at 2026-12-04T12:00:00.000Z.");
  });

  it("titles the thread with the job and its repository", () => {
    const q = jobBoard(previewFleet()).stuck[0];
    expect(t3Title(q)).toContain(` in ${q.job.repo}`);
  });
});

describe("sending to T3", () => {
  beforeEach(() => useT3Sends.setState({ sends: {} }));

  it("starts one thread per job while a send is in flight or done", async () => {
    let starts = 0;
    let finish: (t: T3Handoff) => void = () => {};
    const start = () => { starts += 1; return new Promise<T3Handoff>((resolve) => { finish = resolve; }); };
    const first = useT3Sends.getState().send("org:1", "brief", start);
    void useT3Sends.getState().send("org:1", "brief", start);
    expect(useT3Sends.getState().sends["org:1"]).toEqual({ kind: "sending" });
    finish(started);
    await first;
    await useT3Sends.getState().send("org:1", "brief", start);
    expect(starts).toBe(1);
    expect(useT3Sends.getState().sends["org:1"]).toEqual(sent);
  });

  it("keeps the error sentence and the brief after a failure, and allows a retry", async () => {
    await useT3Sends.getState().send("org:1", "the brief", () => Promise.reject("No checkout of acme-demo/web was found in ~/projects."));
    expect(useT3Sends.getState().sends["org:1"]).toEqual({ kind: "failed", message: "No checkout of acme-demo/web was found in ~/projects.", brief: "the brief" });
    await useT3Sends.getState().send("org:1", "the brief", () => Promise.resolve(started));
    expect(useT3Sends.getState().sends["org:1"]).toEqual(sent);
  });

  it("never sends again after an unconfirmed result", async () => {
    let starts = 0;
    const unconfirmed = (): Promise<T3Handoff> => { starts += 1; return Promise.resolve({ kind: "unconfirmed", message: "Check T3 Code." }); };
    await useT3Sends.getState().send("org:1", "the brief", unconfirmed);
    await useT3Sends.getState().send("org:1", "the brief", unconfirmed);
    expect(starts).toBe(1);
    expect(useT3Sends.getState().sends["org:1"]).toEqual({ kind: "unconfirmed", message: "Check T3 Code.", brief: "the brief" });
  });

  it("keys a send by organization and job", () => {
    const q = jobBoard(previewFleet()).stuck[0];
    expect(sendKey(q)).toBe(`${q.org}:${q.job.id}`);
  });
});
