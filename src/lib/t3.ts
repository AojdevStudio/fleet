import { create } from "zustand";
import type { FleetIssue } from "../bindings/FleetIssue";
import type { FleetJobScanIssue } from "../bindings/FleetJobScanIssue";
import type { FleetView } from "../bindings/FleetView";
import type { MachineView } from "../bindings/MachineView";
import type { QueuedJobView } from "../bindings/QueuedJobView";
import type { RunnerView } from "../bindings/RunnerView";
import type { T3Handoff } from "../bindings/T3Handoff";
import { shortDuration } from "./format";
import { findMachine, findRunner } from "./nav";
import { poolWait } from "./pools";

/** One send per stuck job or finding, shared by every place that shows it. */
export type T3Send =
  | { kind: "sending" }
  | { kind: "sent"; threadId: string; threadUrl: string | null; projectDir: string }
  /** T3 Code may have started a thread. A second send could start another, so none is offered. */
  | { kind: "unconfirmed"; message: string; brief: string }
  | { kind: "failed"; message: string; brief: string };

export function sendKey(q: QueuedJobView): string {
  return `${q.org}:${q.job.id}`;
}

/** A finding's send. A changed fingerprint is a new problem, so it gets its own send. IDs hold
 * colons, so the pair is JSON-encoded to keep two findings from sharing a key. */
export function issueSendKey(issue: FleetIssue): string {
  return `issue:${JSON.stringify([issue.id, issue.fingerprint])}`;
}

/** The repository the finding is about: a runner's current job, or the stuck job. */
export function issueRepo(view: FleetView, issue: FleetIssue): string | null {
  const job = issue.runnerKey ? findRunner(view, issue.runnerKey)?.currentJob : null;
  if (job) return job.repo;
  if (issue.category !== "queue") return null;
  return view.queue.jobs.find((q) => `queue:${q.org}:${q.job.id}` === issue.id)?.job.repo ?? null;
}

function connectionText(m: MachineView): string {
  const c = m.connection;
  switch (c.kind) {
    case "connected": return `connected, read at ${c.checkedAt}`;
    case "stale": return `last read at ${c.checkedAt}. ${c.reason}`;
    case "offline": return `offline on the tailnet${c.lastSeen ? `, last seen at ${c.lastSeen}` : ""}`;
    case "error": return `error: ${c.detail}`;
    case "disabled": return "SSH checks off (enabled = false in inventory)";
    case "pending": return "not read yet";
  }
}

function tailnetText(m: MachineView): string {
  const s = m.tailnetStatus;
  switch (s.kind) {
    case "peer": {
      const t = m.tailnet;
      const where = t ? `${t.dnsName ?? t.hostname}, ${t.online ? "online" : `offline${t.lastSeen ? ` since ${t.lastSeen}` : ""}`}` : "matched";
      const cached = s.stale ? " (cached tailnet state)" : "";
      return `${where}${cached}${s.sshOverTailnet ? ", SSH over the tailnet" : ", SSH over another network"}`;
    }
    case "thisMac": return `this Mac, ${s.online === true ? "online" : s.online === false ? "offline" : "state unknown"}`;
    case "notInstalled": return "no Tailscale on the machine, SSH over the LAN";
    case "notFound": return "no tailnet node matches";
  }
}

function machineLines(m: MachineView): string[] {
  const warnings = (m.diagnostics?.checks ?? []).filter((c) => c.status === "warn").map((c) => `${c.title}: ${c.value}`);
  return [
    "## Machine",
    `- Name: ${m.displayName}${m.thisMac ? " (the Mac that runs Fleet)" : ""}`,
    `- SSH target: ${m.desired?.host.sshTarget ?? (m.host || "none")}`,
    `- Connection: ${connectionText(m)}`,
    `- Tailnet: ${tailnetText(m)}`,
    `- Warnings from its checks: ${warnings.length ? warnings.join("; ") : "none"}`,
    "",
  ];
}

function runnerLines(view: FleetView, key: string): string[] {
  const r = findRunner(view, key);
  if (!r) return ["## Runner", `- ${key}: Fleet no longer lists it.`, ""];
  const job = r.currentJob;
  return [
    "## Runner",
    `- Name: ${r.name}`,
    `- Activity: ${r.activity.kind}`,
    `- GitHub: ${r.github ? `${r.github.status}${r.github.busy ? ", busy" : ""} at ${r.github.asOf}${r.github.stale ? " (old data)" : ""}` : "not listed"}`,
    `- Labels: ${r.github?.labels.length ? r.github.labels.join(", ") : "none known"}`,
    `- Current job: ${job ? `${job.name} in ${job.repo}${job.htmlUrl ? ` (${job.htmlUrl})` : ""}` : "none"}`,
    "",
  ];
}

/** A self-contained brief for an agent that has never seen Fleet, about one finding. */
export function issueBrief(view: FleetView, issue: FleetIssue, now: number): string {
  const machine = findMachine(view, issue.machineId);
  const flags = [
    issue.stale && "Fleet's data for this is old, so check the current state first.",
    issue.muted && "Notifications for this are paused.",
  ].filter((f) => typeof f === "string");
  return [
    `Fleet, the runner dashboard, flagged this: ${issue.title}`,
    "Find the cause and fix it. Then report back what you found and what you changed.",
    "",
    "## Finding",
    `- Title: ${issue.title}`,
    `- Category: ${issue.category}`,
    `- Detail: ${issue.detail}`,
    "",
    "## What Fleet says to do",
    issue.action,
    ...flags,
    "",
    ...(machine ? machineLines(machine) : issue.machineId ? ["## Machine", `- ${issue.machineId}: Fleet no longer lists it.`, ""] : []),
    ...(issue.runnerKey ? runnerLines(view, issue.runnerKey) : []),
    "## Where this comes from",
    `- Inventory: ${view.plan.inventoryPath || "not set"}`,
    `- Fleet's view is from ${view.generatedAt}. Fleet sent this brief at ${new Date(now).toISOString()}.`,
    "",
    "## Safety",
    "Diagnose with read-only commands first. Keep secrets and tokens out of logs and replies. Review a plan before you change a runner or a machine.",
  ].join("\n");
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
    ...(matches.length ? matches : [q.pool ? `None beforehand. The pool starts a runner for each job. ${poolWait(view, q)}.` : "No runner matches this job's labels for this repository."]),
    ...(q.runnersKnown || q.pool ? [] : ["Fleet has no current runner list from GitHub, so these states may be old."]),
    "",
    "## Where this comes from",
    `Fleet's last job scan was at ${view.queue.asOf ?? "an unknown time"}${view.queue.complete ? "" : ", and it was partial"}. Fleet sent this brief at ${new Date(now).toISOString()}.`,
    "Runner-group access rules can still keep a job off a matching runner, and GitHub's API doesn't show that per job.",
  ].join("\n");
}

/** A self-contained brief for an agent helping configure or fix the Fleet thread broker connection. */
export function brokerSetupBrief(
  view: FleetView,
  address: string,
  tokenFile: string,
  error: string | null,
  now: number,
): string {
  return [
    "Set up or fix Load balancing (the Fleet thread broker connection) in Runner Dashboard.",
    "Inspect the running Fleet thread broker and local config, verify the URL and bearer token file on this Mac, and configure Runner Dashboard so GET /v1/threads succeeds.",
    "",
    "## Current state",
    `- Saved or draft address: ${address.trim() || "not set"}`,
    `- Saved or draft token file: ${tokenFile.trim() || "not set"}`,
    `- Latest error: ${error ?? (view.broker.state === "failed" ? view.broker.error : "none")}`,
    `- Inventory: ${view.plan.inventoryPath || "not set"}`,
    `- Sent at: ${new Date(now).toISOString()}`,
    "",
    "## Safety",
    "Read-only checks first. Keep bearer tokens out of logs, replies, and Git commits. Store only the token file path in Runner Dashboard settings.",
  ].join("\n");
}

/** A self-contained brief for an agent helping resolve GitHub repository job-scan issues. */
export function githubScanBrief(
  view: FleetView,
  orgLogin: string,
  issues: readonly FleetJobScanIssue[],
  now: number,
): string {
  return [
    `Fix GitHub job-scan issues for ${orgLogin} in Runner Dashboard.`,
    "Check why each repository below failed to scan (token scope, disabled Actions, or too many runs) and fix access or adjust the account's repository scope.",
    "",
    "## Repositories with scan issues",
    ...issues.map((i) => `- ${i.repo}: ${i.reason}`),
    "",
    "## Context",
    `- Account: ${orgLogin}`,
    `- Inventory: ${view.plan.inventoryPath || "not set"}`,
    `- Sent at: ${new Date(now).toISOString()}`,
    "",
    "## Safety",
    "Diagnose with read-only gh commands first. Keep tokens out of logs and replies.",
  ].join("\n");
}

/** A self-contained brief for an agent reviewing an unmonitored host (`enabled = false`). */
export function hostChecksBrief(view: FleetView, machine: MachineView, now: number): string {
  return [
    `Review and enable SSH checks for ${machine.displayName} in Runner Dashboard.`,
    "Verify SSH reachability and Tailnet identity first, then set enabled = true for this host in the inventory if it is ready to be checked.",
    "",
    ...machineLines(machine),
    "## Where this comes from",
    `- Inventory: ${view.plan.inventoryPath || "not set"}`,
    `- Sent at: ${new Date(now).toISOString()}`,
    "",
    "## Safety",
    "Diagnose with read-only commands first. Never commit private hostnames or inventory/fleet.toml.",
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
      put(handoff.kind === "started"
        ? { kind: "sent", threadId: handoff.threadId, threadUrl: handoff.threadUrl, projectDir: handoff.projectDir }
        : { kind: "unconfirmed", message: handoff.message, brief });
    } catch (error) {
      put({ kind: "failed", message: error instanceof Error ? error.message : String(error), brief });
    }
  },
}));
