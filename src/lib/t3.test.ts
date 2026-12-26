import fc from "fast-check";
import { beforeEach, describe, expect, it } from "vitest";
import type { FleetIssue } from "../bindings/FleetIssue";
import type { FleetIssueCategory } from "../bindings/FleetIssueCategory";
import type { T3Handoff } from "../bindings/T3Handoff";
import { jobBoard } from "./board";
import { allRunners, findRunner } from "./nav";
import { previewFleet } from "./preview";
import { issueBrief, issueRepo, issueSendKey, sendKey, stuckJobBrief, t3Title, useT3Sends, type T3Send } from "./t3";

const started: T3Handoff = { kind: "started", threadId: "thread-1", projectDir: "/projects/web", threadUrl: "https://app.t3.codes/threads/env/thread-1" };
const sent = { kind: "sent", threadId: "thread-1", projectDir: "/projects/web", threadUrl: "https://app.t3.codes/threads/env/thread-1" };

const CATEGORIES: FleetIssueCategory[] = ["alert", "diagnostic", "inventory", "connection", "runner", "queue", "pool", "github", "tailnet", "storage", "operation"];

/** Any finding, pointing at a machine or runner the preview fleet has, one it doesn't, or none. */
function arbitraryIssue(machineIds: string[], runnerKeys: string[]): fc.Arbitrary<FleetIssue> {
  return fc.record({
    id: fc.string({ minLength: 1 }),
    category: fc.constantFrom(...CATEGORIES),
    title: fc.string({ minLength: 1 }),
    detail: fc.string({ minLength: 1 }),
    action: fc.string({ minLength: 1 }),
    machineId: fc.option(fc.oneof(fc.constantFrom(...machineIds), fc.constant("inv:gone"))),
    runnerKey: fc.option(fc.oneof(fc.constantFrom(...runnerKeys), fc.constant("gh:gone:1"))),
    stale: fc.boolean(),
    muted: fc.boolean(),
    fix: fc.constant(null),
    cleared: fc.boolean(),
    fingerprint: fc.string(),
  });
}

describe("finding brief and key", () => {
  const view = previewFleet();
  const issues = arbitraryIssue(view.machines.map((m) => m.id), allRunners(view).map((r) => r.key));

  it("keys a send by finding and fingerprint, so a changed problem gets a fresh send", () => {
    // IDs and fingerprints hold colons, so a tiny alphabet makes near-collisions common.
    const part = fc.string({ unit: fc.constantFrom("a", ":"), maxLength: 4 });
    const keyed = fc.tuple(issues, part, part).map(([issue, id, fingerprint]) => ({ ...issue, id, fingerprint }));
    fc.assert(fc.property(keyed, keyed, (a, b) => {
      const same = a.id === b.id && a.fingerprint === b.fingerprint;
      expect(issueSendKey(a) === issueSendKey(b)).toBe(same);
    }), { numRuns: 300 });
  });

  it("always names the finding, what to do and when, and never prints a missing value", () => {
    fc.assert(fc.property(issues, fc.integer({ min: 0, max: 4_000_000_000_000 }), (issue, now) => {
      const brief = issueBrief(view, issue, now);
      for (const text of [issue.title, issue.detail, issue.action, new Date(now).toISOString(), view.generatedAt, "## Safety"]) {
        expect(brief).toContain(text);
      }
      const generated = brief.replaceAll(issue.title, "").replaceAll(issue.detail, "").replaceAll(issue.action, "");
      expect(generated).not.toMatch(/\bundefined\b|\bnull\b|\[object /);
      if (issue.machineId) expect(brief).toContain("## Machine");
      if (issue.runnerKey) expect(brief).toContain("## Runner");
    }), { numRuns: 300 });
  });

  it("finds the repository from a runner's current job or the stuck job, and none otherwise", () => {
    const busy = allRunners(view).find((r) => r.currentJob)!;
    const stuck = jobBoard(view).stuck[0];
    const base: FleetIssue = { id: "x", category: "runner", title: "t", detail: "d", action: "a", machineId: null, runnerKey: null,
      stale: false, muted: false, fix: null, cleared: false, fingerprint: "f" };
    expect(issueRepo(view, { ...base, runnerKey: busy.key })).toBe(busy.currentJob!.repo);
    expect(issueRepo(view, { ...base, category: "queue", id: `queue:${stuck.org}:${stuck.job.id}` })).toBe(stuck.job.repo);
    expect(issueRepo(view, { ...base, category: "alert", machineId: view.machines[0].id })).toBeNull();
  });
});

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

  it("starts a thread only when nothing was sent or the last send failed, per key", async () => {
    type Outcome = "started" | "unconfirmed" | "failed";
    const op = fc.record({ key: fc.constantFrom("a", "b", "c"), outcome: fc.constantFrom<Outcome>("started", "unconfirmed", "failed"), twice: fc.boolean() });
    await fc.assert(fc.asyncProperty(fc.array(op, { maxLength: 20 }), async (ops) => {
      useT3Sends.setState({ sends: {} });
      const model: Record<string, Outcome> = {};
      let starts = 0;
      let expected = 0;
      for (const { key, outcome, twice } of ops) {
        const start = (): Promise<T3Handoff> => {
          starts += 1;
          return outcome === "failed" ? Promise.reject(new Error("no")) : Promise.resolve(outcome === "started" ? started : { kind: "unconfirmed", message: "maybe" });
        };
        const first = useT3Sends.getState().send(key, "brief", start);
        // A second press while the first is in flight never starts another thread.
        const second = twice ? useT3Sends.getState().send(key, "brief", start) : Promise.resolve();
        await Promise.all([first, second]);
        if (model[key] === undefined || model[key] === "failed") {
          expected += 1;
          model[key] = outcome;
        }
        const state: T3Send | undefined = useT3Sends.getState().sends[key];
        expect(state?.kind).toBe({ started: "sent", unconfirmed: "unconfirmed", failed: "failed" }[model[key]]);
      }
      expect(starts).toBe(expected);
    }), { numRuns: 200 });
  });

  it("keys a send by organization and job", () => {
    const q = jobBoard(previewFleet()).stuck[0];
    expect(sendKey(q)).toBe(`${q.org}:${q.job.id}`);
  });
});
