/**
 * Every word the Load balancing view shows, in one table. Each entry names the field it comes from,
 * and says only what that field holds. A test holds the table to the wording rule and keeps every
 * other string of the view out of its components.
 */
import type { FleetRequestState } from "../bindings/FleetRequestState";
import type { FleetVerdict } from "../bindings/FleetVerdict";

export const LB_TEXT = {
  title: "Load balancing",
  /** `FleetBroker.state`, and for `current`, `board.totals.held`. */
  sidebar: {
    notConfigured: "Not set up",
    checking: "Checking",
    held: (n: number) => `${n} held`,
    failed: "Read failed",
  },
  /** One line under the title, from `FleetBroker`. */
  status: {
    notConfigured: "No Fleet service address is set.",
    toSettings: "Go to Settings",
    /** `checking` holds a setting, so a new token file for the same address starts over. */
    checking: (address: string) => `No read under the saved setting for ${address} has finished yet.`,
    current: (address: string, readAt: string) => `Read ${address} at ${readAt}.`,
    failed: (address: string, failedAt: string) => `The latest read of ${address} failed at ${failedAt}.`,
    /** `failed.last.readAt`. */
    lastBoard: (readAt: string) => `The board below is from the read at ${readAt}.`,
    /** `failed.last` is null. */
    noLastBoard: "No read under this setting has returned a board.",
  },
  requests: {
    heading: "Requests",
    /** `requests.length` and `totals.requests`. */
    listed: (listed: number, total: number) => `newest ${listed} of ${total}`,
    /** `totals`, as the broker counted every stored request. */
    totals: "Broker totals",
    futureDated: (n: number) => `${n} dated after the read`,
    /** `requests` is empty. */
    empty: "The broker sent no requests.",
    /** `decidedMs`, and `nowMs - decidedMs` when that is not negative. */
    decided: (at: string) => `Decided ${at}`,
    age: (duration: string) => `${duration} before the read`,
    /** `verdicts`. */
    verdicts: "Verdicts at the decision",
    /** The cell of `environment`, for a request in any state but `ranLocally`. */
    granted: "Granted",
  },
  slots: {
    heading: "Slots",
    /** The count of `holds` for the environment, and its `policy` limit. */
    held: (held: number, limit: number) => `${held} of ${limit} held`,
    /** An environment in `holds` that no `policy` entry names. */
    heldNoLimit: (held: number) => `${held} held, not in the policy`,
    /** `policy` names no environment and `holds` is empty. */
    empty: "The policy names no environment.",
  },
  /** Marks a board from `failed.last` wherever it shows. */
  readAt: (readAt: string) => `read at ${readAt}`,
  settings: {
    heading: "Fleet service",
    intro: "With live data, this app reads the board of the Fleet service at this address. It stores the path of the token file, never the token.",
    addressLabel: "Fleet service address",
    addressPlaceholder: "Address, such as https://fleet.example.com",
    tokenLabel: "Token file",
    tokenPlaceholder: "Path of the token file",
    save: "Save",
    remove: "Remove",
  },
} as const;

/** The label of each request state the broker records. */
export function stateLabel(state: FleetRequestState): string {
  switch (state) {
    case "waiting":
      return "Waiting";
    case "held":
      return "Held";
    case "finished":
      return "Finished";
    case "withdrawn":
      return "Withdrawn";
    case "ranLocally":
      return "Left to caller";
  }
}

/** The label of each verdict the broker records for an environment in one decision. */
export function verdictLabel(verdict: FleetVerdict): string {
  switch (verdict.kind) {
    case "free":
      return `Free, ${verdict.slots} ${verdict.slots === 1 ? "slot" : "slots"}`;
    case "disabled":
      return "Disabled";
    case "restricted":
      return "Project not allowed";
    case "missing":
      return "No sample";
    case "stale":
      return "Stale sample";
    case "pressure":
      return "Pressure";
    case "noProject":
      return "No project";
    case "noModel":
      return "No model";
    case "hostFull":
      return "Machine limit reached";
    case "busy":
      return "Busy";
    case "cpu":
      return "Not enough CPU";
    case "memory":
      return "Not enough memory";
  }
}
