/** What the Overview says about each machine's health and configuration, from the last saved answer. */
import type { FleetCheckResult } from "../bindings/FleetCheckResult";
import type { FleetCheckState } from "../bindings/FleetCheckState";
import type { FleetMachineChecks } from "../bindings/FleetMachineChecks";
import type { MachineView } from "../bindings/MachineView";
import { plural, timeAgo } from "./format";
import type { Tone } from "./status";

export type CheckKind = "health" | "config";

/** `max_age_minutes` in the plan that `integrations/read-checks/README.md` shows. The answer doesn't carry it. */
const MAX_AGE_MS = 30 * 60_000;
/** `FUTURE_SECONDS` in `integrations/read-checks/report.py`. */
const FUTURE_MS = 120_000;

export type ShownState = FleetCheckState | "missing";

export interface ShownCheck {
  state: ShownState;
  label: string;
  tone: Tone;
  hollow: boolean;
  /** Why it isn't clean. Null when clean. */
  reason: string | null;
}

const WORDS: Record<CheckKind, Record<ShownState, string>> = {
  health: {
    clean: "Healthy", found: "Fault", partlyRead: "Unknown", unknown: "Unknown", stale: "Stale", denied: "Denied", unavailable: "Unavailable", missing: "Missing",
  },
  config: {
    clean: "Match", found: "Drift", partlyRead: "Not fully read", unknown: "Unknown", stale: "Stale", denied: "Denied", unavailable: "Unavailable", missing: "Missing",
  },
};

/** Only a clean, current result is a filled green dot. */
const LOOK: Record<ShownState, { tone: Tone; hollow: boolean }> = {
  clean: { tone: "ok", hollow: false },
  found: { tone: "bad", hollow: false },
  partlyRead: { tone: "warn", hollow: true },
  unknown: { tone: "warn", hollow: true },
  stale: { tone: "warn", hollow: true },
  denied: { tone: "bad", hollow: true },
  unavailable: { tone: "muted", hollow: false },
  missing: { tone: "muted", hollow: true },
};

function shown(kind: CheckKind, state: ShownState, reason: string | null): ShownCheck {
  const drift = kind === "config" && state === "found";
  return { state, label: WORDS[kind][state], ...LOOK[state], ...(drift && { tone: "warn" as const }), reason };
}

/**
 * One result as it stands at `now`, with the rules of `report.py`: a refusal stays a refusal at any
 * age, a result from the future is unknown, and any other old result is stale.
 */
export function shownCheck(kind: CheckKind, result: FleetCheckResult | null, now: number): ShownCheck {
  if (!result) return shown(kind, "missing", "No saved result for this machine.");
  const { state, detail } = result;
  // The configuration check starts each unread fact with its own state word.
  const why = detail.replace(/(^|; )unknown /g, "$1") || null;
  if (state === "denied" || state === "stale") return shown(kind, state, why);
  const age = now - Date.parse(result.at);
  if (age < -FUTURE_MS) return shown(kind, "unknown", "The result is dated in the future.");
  if (age > MAX_AGE_MS) {
    const was = `Last read “${WORDS[kind][state].toLowerCase()}” ${timeAgo(result.at, now)}.`;
    return shown(kind, "stale", why ? `${was} ${why}` : was);
  }
  if (state === "partlyRead") return shown(kind, state, `No drift found. ${plural(result.unread, "fact")} not read: ${why}`);
  return shown(kind, state, state === "clean" ? null : why);
}

export interface MachineCard {
  key: string;
  name: string;
  /** Null when the answer names a machine that no inventory host matches. */
  machine: MachineView | null;
  checks: FleetMachineChecks | null;
}

/** The first part of a host name. An IP address has no name in it. */
const firstLabel = (name: string | null | undefined) => (name && !/^[\d.]+$|:/.test(name) ? name.toLowerCase().split(".")[0] : undefined);

/** The names a check plan can use for an inventory host: its ID, its name in Slopalytics, or its short name on the tailnet. */
function namesOf(m: MachineView): Set<string | undefined> {
  return new Set([m.desired?.host.id.toLowerCase(), m.desired?.host.slopalytics ?? undefined, firstLabel(m.desired?.host.tailnet), firstLabel(m.tailnet?.dnsName), firstLabel(m.tailnet?.hostname)]);
}

/**
 * Every inventory host and every answered machine, each once. A name that fits no host, or more than
 * one, gets its own card: guessing could put one machine's health on another. Answered machines come first.
 */
export function machineCards(machines: readonly MachineView[], answers: readonly FleetMachineChecks[]): MachineCard[] {
  const named = machines.map((m) => ({ m, names: namesOf(m) }));
  const fits = answers.map((a) => {
    const hosts = named.filter((n) => n.names.has(a.name.toLowerCase()));
    return hosts.length === 1 ? hosts[0]!.m : null;
  });
  const answerFor = (m: MachineView) => {
    const own = answers.filter((_, i) => fits[i] === m);
    return own.length === 1 ? own[0]! : null;
  };
  const hosts = machines.map((m) => ({ key: m.id, name: m.displayName, machine: m, checks: answerFor(m) }));
  const taken = new Set(hosts.map((h) => h.checks));
  const others = answers.filter((a) => !taken.has(a)).map((a) => ({ key: `answer:${a.name}`, name: a.name, machine: null, checks: a }));
  return [...hosts.filter((h) => h.checks), ...others, ...hosts.filter((h) => !h.checks)];
}

/**
 * One line: how many machines are healthy, faulty or not known, then drift. It says "no drift" only
 * when every configuration was read in full just now. A stale finding is counted as an old one.
 */
export function checksSummary(cards: readonly MachineCard[], now: number): string {
  if (cards.length === 0) return "No machines";
  const count = (kind: CheckKind, wanted: ShownState, was?: FleetCheckState) => cards.filter((c) => {
    const result = c.checks?.[kind] ?? null;
    return shownCheck(kind, result, now).state === wanted && (!was || result?.state === was);
  }).length;
  const healthy = count("health", "clean");
  const faulty = count("health", "found");
  const unknown = cards.length - healthy - faulty;
  const drifted = count("config", "found");
  const unread = cards.length - drifted - count("config", "clean");
  const parts: [number, string][] = [
    [healthy, `${healthy} healthy`],
    [faulty, plural(faulty, "fault")],
    [unknown, `${unknown} not known`],
    [count("health", "stale", "found"), plural(count("health", "stale", "found"), "old fault")],
    [drifted, `${drifted} drift`],
    [count("config", "stale", "found"), `${count("config", "stale", "found")} old drift`],
    [unread, `${plural(unread, "config")} not fully read`],
  ];
  const line = [plural(cards.length, "machine"), ...parts.flatMap(([n, text]) => (n > 0 ? [text] : []))];
  return (drifted + unread === 0 ? [...line, "no drift"] : line).join(" · ");
}
