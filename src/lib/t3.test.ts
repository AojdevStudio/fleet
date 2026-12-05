import { beforeEach, describe, expect, it } from "vitest";
import type { T3Thread } from "../bindings/T3Thread";
import { jobBoard } from "./board";
import { findRunner } from "./nav";
import { previewFleet } from "./preview";
import { sendKey, stuckJobBrief, t3Title, useT3Sends } from "./t3";

const thread: T3Thread = { threadId: "thread-1", projectDir: "/projects/web" };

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

  it("says when no runner matches", () => {
    const view = previewFleet();
    const q = jobBoard(view).stuck.find((q) => q.stuck?.reason === "noLabelMatch")!;
    expect(stuckJobBrief(view, q, Date.now())).toContain("No runner has every label this job asks for.");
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
    let finish: (t: T3Thread) => void = () => {};
    const start = () => { starts += 1; return new Promise<T3Thread>((resolve) => { finish = resolve; }); };
    const first = useT3Sends.getState().send("org:1", "brief", start);
    void useT3Sends.getState().send("org:1", "brief", start);
    expect(useT3Sends.getState().sends["org:1"]).toEqual({ kind: "sending" });
    finish(thread);
    await first;
    await useT3Sends.getState().send("org:1", "brief", start);
    expect(starts).toBe(1);
    expect(useT3Sends.getState().sends["org:1"]).toEqual({ kind: "sent", thread });
  });

  it("keeps the error sentence and the brief after a failure, and allows a retry", async () => {
    await useT3Sends.getState().send("org:1", "the brief", () => Promise.reject("No checkout of acme-demo/web was found in ~/projects."));
    expect(useT3Sends.getState().sends["org:1"]).toEqual({ kind: "failed", message: "No checkout of acme-demo/web was found in ~/projects.", brief: "the brief" });
    await useT3Sends.getState().send("org:1", "the brief", () => Promise.resolve(thread));
    expect(useT3Sends.getState().sends["org:1"]).toEqual({ kind: "sent", thread });
  });

  it("keys a send by organization and job", () => {
    const q = jobBoard(previewFleet()).stuck[0];
    expect(sendKey(q)).toBe(`${q.org}:${q.job.id}`);
  });
});
