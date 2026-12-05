import { create } from "zustand";
import type { FleetView } from "../bindings/FleetView";
import type { QueuedJobView } from "../bindings/QueuedJobView";
import type { RunnerView } from "../bindings/RunnerView";
import type { T3Handoff } from "../bindings/T3Handoff";
import { shortDuration } from "./format";
import { findMachine, findRunner } from "./nav";

/** One send per stuck job, shared by every place that shows the job. */
export type T3Send =
  | { kind: "sending" }
  | { kind: "sent"; threadId: string }
  /** T3 Code may have started a thread. A second send could start another, so none is offered. */
  | { kind: "unconfirmed"; message: string; brief: string }
  | { kind: "failed"; message: string; brief: string };

export function sendKey(q: QueuedJobView): string {
  return `${q.org}:${q.job.id}`;
}

export function t3Title(q: QueuedJobView): string {
  const job = q.job.workflowName ? `${q.job.workflowName} · ${q.job.name}` : q.job.name;
  return `${job} in ${q.job.repo}`;
}

function runnerState(view: FleetView, r: RunnerView): string {
  const machine = findMachine(view, r.machineId)?.displayName;
  const github = r.github
    ? `, GitHub said ${r.github.status}${r.github.busy ? " and busy" : ""} at ${r.github.asOf}${r.github.stale ? " (old data)" : ""}`
    : "";
  return `- ${r.name}${machine ? ` on ${machine}` : ""}: ${r.activity.kind}${github}`;
}

/** A self-contained brief for an agent that has never seen Fleet. */
export function stuckJobBrief(view: FleetView, q: QueuedJobView, now: number): string {
  const { job } = q;
  const waited = q.createdAt ? `${shortDuration(Math.round((now - Date.parse(q.createdAt)) / 1000))} (queued at ${q.createdAt})` : "unknown";
  const matches = q.compatibleRunners.map((key) => {
    const r = findRunner(view, key);
    return r ? runnerState(view, r) : `- ${key}: state not known`;
  });
  return [
    `A GitHub Actions job in ${job.repo} is stuck in the queue. Fleet, the runner dashboard, flagged it.`,
    "Find out why it is stuck and fix it. Then report back what you found and what you changed.",
    "",
    "## Job",
    `- Repository: ${job.repo}`,
    `- Workflow: ${job.workflowName ?? "unknown"}`,
    `- Job: ${job.name}`,
    `- Branch: ${job.branch ?? "unknown"}`,
    `- Run: ${job.htmlUrl ?? "no link"}`,
    `- Waited: ${waited}`,
    `- Runner labels it asks for: ${job.labels.length ? job.labels.join(", ") : "none"}`,
    "",
    "## Why Fleet says it is stuck",
    q.stuck?.detail ?? "Fleet doesn't mark it stuck right now.",
    "",
    "## Runners that match its labels",
    ...(matches.length ? matches : ["No runner matches this job's labels for this repository."]),
    ...(q.runnersKnown ? [] : ["Fleet has no current runner list from GitHub, so these states may be old."]),
    "",
    "## Where this comes from",
    `Fleet's last job scan was at ${view.queue.asOf ?? "an unknown time"}${view.queue.complete ? "" : ", and it was partial"}. Fleet sent this brief at ${new Date(now).toISOString()}.`,
    "Runner-group access rules can still keep a job off a matching runner, and GitHub's API doesn't show that per job.",
  ].join("\n");
}

interface T3Sends {
  sends: Record<string, T3Send>;
  /** Starts a thread unless this job is already sending or sent. */
  send: (key: string, brief: string, start: () => Promise<T3Handoff>) => Promise<void>;
}

export const useT3Sends = create<T3Sends>((set, get) => ({
  sends: {},
  send: async (key, brief, start) => {
    const current = get().sends[key];
    if (current && current.kind !== "failed") return;
    const put = (s: T3Send) => set((state) => ({ sends: { ...state.sends, [key]: s } }));
    put({ kind: "sending" });
    try {
      const handoff = await start();
      put(handoff.kind === "started" ? { kind: "sent", threadId: handoff.threadId } : { kind: "unconfirmed", message: handoff.message, brief });
    } catch (error) {
      put({ kind: "failed", message: error instanceof Error ? error.message : String(error), brief });
    }
  },
}));
