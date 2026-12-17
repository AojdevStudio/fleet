/**
 * The Load balancing view's model, derived from `FleetView.broker` only. Every count is a count of
 * what the board holds, and every age uses the broker's own clock from the same read.
 */
import type { FleetBoardRead } from "../bindings/FleetBoardRead";
import type { FleetBoardRequest } from "../bindings/FleetBoardRequest";
import type { FleetBoardTotals } from "../bindings/FleetBoardTotals";
import type { FleetBroker } from "../bindings/FleetBroker";
import type { FleetRequestState } from "../bindings/FleetRequestState";
import type { FleetVerdict } from "../bindings/FleetVerdict";
import type { MachineView } from "../bindings/MachineView";
import { LB_TEXT } from "./loadBalancingText";

/** The board to show: the current read, or after a failed read the last good one, marked stale. */
export type ShownBoard = { read: FleetBoardRead; stale: boolean };

export function shownBoard(broker: FleetBroker): ShownBoard | null {
  switch (broker.state) {
    case "notConfigured":
    case "checking":
      return null;
    case "current":
      return { read: broker.read, stale: false };
    case "failed":
      return broker.last && { read: broker.last, stale: true };
  }
}

/** The sidebar row's trailing text: the read state, or the held and waiting counts the broker gave. */
export function sidebarText(broker: FleetBroker): string {
  switch (broker.state) {
    case "notConfigured":
      return LB_TEXT.sidebar.notConfigured;
    case "checking":
      return LB_TEXT.sidebar.checking;
    case "current":
      return LB_TEXT.sidebar.held(broker.read.board.totals.held, broker.read.board.totals.waiting);
    case "failed":
      return LB_TEXT.sidebar.failed;
  }
}

/** An environment ID, with the machine whose inventory host names it as its `t3Environment`. */
export type Place = { environment: string; machine: { id: string; name: string } | null };

/** Environment ID to machine, from each inventory host's `t3Environment`. */
export type Machines = ReadonlyMap<string, { id: string; name: string }>;

export function environmentMachines(machines: readonly MachineView[]): Machines {
  return new Map(
    machines.flatMap((m) => {
      const environment = m.desired?.host.t3Environment;
      return environment ? [[environment, { id: m.id, name: m.displayName }] as const] : [];
    }),
  );
}

const place = (environment: string, machines: Machines): Place => ({ environment, machine: machines.get(environment) ?? null });

export type VerdictCell = { place: Place; verdict: FleetVerdict; granted: boolean };

export type RequestRow = {
  key: string;
  project: string;
  model: string;
  state: FleetRequestState;
  place: Place | null;
  decidedMs: number;
  /** `nowMs - decidedMs` on the broker's clock. Null when the decision is dated after the read. */
  ageMs: number | null;
  cells: VerdictCell[];
};

/** One environment's holds. `limit` is the policy's, null when no policy entry names it. */
export type SlotRow = { place: Place; held: number; limit: number | null };

/** One policy host: the holds on all its environments, against the limit they share. */
export type SharedRow = { host: string; held: number; limit: number; environments: number };

export type BoardModel = {
  readAt: string;
  stale: boolean;
  totals: FleetBoardTotals;
  requests: RequestRow[];
  slots: SlotRow[];
  shared: SharedRow[];
};

/** How many `holds` entries name `environment`. */
export function heldIn(holds: Readonly<Record<string, string>>, environment: string): number {
  return Object.values(holds).filter((e) => e === environment).length;
}

/** The policy limit of each environment the policy names. */
function limits(read: FleetBoardRead): Map<string, number> {
  return new Map(
    Object.values(read.board.policy.hosts).flatMap((host) =>
      Object.entries(host.environments).map(([id, e]) => [id, e.limit] as const),
    ),
  );
}

function requestRow(r: FleetBoardRequest, nowMs: number, machines: Machines): RequestRow {
  // A request left to its caller records the caller's environment, which the broker did not grant.
  const granted = r.state === "ranLocally" ? null : r.environment;
  return {
    key: r.key,
    project: r.project,
    model: r.model,
    state: r.state,
    place: r.environment === null ? null : place(r.environment, machines),
    decidedMs: r.decidedMs,
    ageMs: r.decidedMs > nowMs ? null : nowMs - r.decidedMs,
    cells: Object.entries(r.verdicts).map(([id, verdict]) => ({ place: place(id, machines), verdict, granted: id === granted })),
  };
}

export function boardModel({ read, stale }: ShownBoard, machines: Machines): BoardModel {
  const { board } = read;
  const limit = limits(read);
  const environments = [...new Set([...limit.keys(), ...Object.values(board.holds).sort()])];
  return {
    readAt: read.readAt,
    stale,
    totals: board.totals,
    requests: board.requests.map((r) => requestRow(r, board.nowMs, machines)),
    slots: environments.map((id) => ({ place: place(id, machines), held: heldIn(board.holds, id), limit: limit.get(id) ?? null })),
    shared: Object.entries(board.policy.hosts).map(([host, h]) => {
      const ids = Object.keys(h.environments);
      return { host, held: ids.reduce((n, id) => n + heldIn(board.holds, id), 0), limit: h.limit, environments: ids.length };
    }),
  };
}

/** A machine's line on its own pane: its environment's holds on the shown board. */
export type MachineLine = { held: number; limit: number | null; readAt: string; stale: boolean };

export function machineLine(broker: FleetBroker, environment: string | null): MachineLine | null {
  const shown = shownBoard(broker);
  if (!shown || !environment) return null;
  return {
    held: heldIn(shown.read.board.holds, environment),
    limit: limits(shown.read).get(environment) ?? null,
    readAt: shown.read.readAt,
    stale: shown.stale,
  };
}
