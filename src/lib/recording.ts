import type { CirroView } from "../bindings/CirroView";
import type { RecordingEvidence } from "../bindings/RecordingEvidence";
import { timeAgo } from "./format";
import type { Tone } from "./status";

/** One tile of the Recording row. */
export interface RecordingFact {
  tone: Tone;
  value: string;
  sub: string;
  hollow?: boolean;
  /** Greyed: the numbers come from a report older than the stale limit. */
  stale?: boolean;
}

const RESULT = {
  succeeded: { label: "Succeeded", tone: "ok" },
  failed: { label: "Failed", tone: "bad" },
  rejected: { label: "Rejected", tone: "warn" },
} as const satisfies Record<string, { label: string; tone: Tone }>;

export function cirroFact(c: CirroView, thisMac: boolean): RecordingFact {
  const where = thisMac ? "read on this Mac" : "read over SSH";
  switch (c.kind) {
    case "installed": {
      // The tile is narrow: the version is the value, and its commit SHA goes on the line under it
      // at 12 characters, as the app shows SHAs elsewhere.
      const commit = /^(.+?)\s*\(([0-9a-f]{7,})\)$/.exec(c.version);
      return commit
        ? { tone: "ok", value: commit[1], sub: `${commit[2].slice(0, 12)}, ${where}` }
        : { tone: "ok", value: c.version, sub: where };
    }
    case "notInstalled":
      return { tone: "muted", value: "Not installed", sub: `no cirro found, ${where}`, hollow: true };
    case "unread":
      return { tone: "bad", value: "Unknown", sub: c.reason, hollow: true };
    case "pending":
      return { tone: "muted", value: "Checking…", sub: where, hollow: true };
  }
}

/** Why the evidence tiles show no numbers, or null when they show current ones. */
function noEvidence(e: RecordingEvidence): RecordingFact | null {
  switch (e.kind) {
    case "notLinked":
      return { tone: "muted", value: "Not linked", sub: "not linked to Slopalytics", hollow: true };
    case "pending":
      return { tone: "muted", value: "Checking…", sub: "reading Slopalytics", hollow: true };
    case "down":
      return { tone: "bad", value: "Unknown", sub: "Slopalytics didn't answer", hollow: true };
    case "current":
      return null;
  }
}

export function attemptFact(e: RecordingEvidence, now: number): RecordingFact {
  if (e.kind !== "current") return noEvidence(e)!;
  const stale = e.scanStale;
  const a = e.lastAttempt;
  if (e.scannedAt === null) return { tone: "muted", value: "Unknown", sub: "usage report never read", hollow: true, stale };
  if (!a) return { tone: "muted", value: "None", sub: `no attempts in ${e.windowDays} days`, hollow: true, stale };
  const result = RESULT[a.result];
  const sub = [a.tool, a.step, timeAgo(a.at, now), a.error].filter(Boolean).join(" · ");
  return { tone: result.tone, value: result.label, sub, hollow: stale, stale };
}

export function proofFact(e: RecordingEvidence): RecordingFact {
  if (e.kind !== "current") return noEvidence(e)!;
  const stale = e.attributionStale;
  const p = e.proof;
  if (p.kind === "noUiPrs") return { tone: "muted", value: "No UI PRs", sub: `none merged in ${e.windowDays} days`, hollow: true, stale };
  const tone: Tone = p.withProof === p.uiPrs ? "ok" : p.withProof === 0 ? "bad" : "warn";
  return { tone, value: p.rate, sub: p.summary, hollow: stale, stale };
}

/** The plain stale mark: which Slopalytics data was never read or is older than its limit, or null. */
export function staleMark(e: RecordingEvidence): string | null {
  if (e.kind !== "current") return null;
  const neverRead = e.scanStale && e.scannedAt === null;
  const old = [e.scanStale && !neverRead && "this machine's usage report", e.attributionStale && "the PR attribution"].filter(Boolean);
  const oldText = old.length ? `${old.join(" and ")} ${old.length > 1 ? "are" : "is"} older than 2 hours.` : "";
  if (neverRead) return `Stale: Slopalytics never read this machine's usage report.${oldText && ` ${oldText[0].toUpperCase()}${oldText.slice(1)}`}`;
  return oldText ? `Stale: ${oldText}` : null;
}
