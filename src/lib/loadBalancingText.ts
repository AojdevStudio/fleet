/**
 * Every word the Load balancing view shows, in one table. Each entry names the field it comes from,
 * and says only what that field holds. A test holds the table to the wording rule and keeps every
 * other string of the view out of its components.
 */
import type { FleetRequestState } from "../bindings/FleetRequestState";
import type { FleetVerdict } from "../bindings/FleetVerdict";

export const LB_TEXT = {
  title: "Load balancing",
  /** `FleetBroker.state`, and for `current`, `board.totals.held` and `board.totals.waiting`. */
  sidebar: {
    notConfigured: "Not set up",
    checking: "Checking",
    held: (held: number, waiting: number) => (waiting > 0 ? `${held} held, ${waiting} waiting` : `${held} held`),
    failed: "Read failed",
  },
  /** One line under the title, from `FleetBroker`. */
  status: {
    notConfigured: "No Fleet service address is set.",
    editConnection: "Edit connection",
    closeEditor: "Close",
    /** `failed`: asks for a new read through the app's refresh, as Check now does. */
    tryAgain: "Try again",
    /** `checking` holds a setting, so a new token file for the same address starts over. */
    checking: (address: string) => `No read under the saved setting for ${address} has finished yet.`,
    current: (address: string, readAt: string) => `Read ${address} at ${readAt}.`,
    /** The latest read that landed, which is under the saved setting. */
    failed: (address: string, failedAt: string) => `The latest read under the saved setting for ${address} failed at ${failedAt}.`,
    /** `failed.last.readAt`. */
    lastBoard: (readAt: string) => `The board below is from the read at ${readAt}.`,
    /** `failed.last` is null. */
    noLastBoard: "No read under the saved setting has returned a board.",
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
  /**
   * Each `policy.hosts` entry: the count of `holds` on its environments against its `limit`, the
   * sum `host_free` takes from that limit in `decide` (threads.rs).
   */
  shared: {
    heading: "Shared limits",
    held: (held: number, limit: number, environments: number) =>
      `${held} of ${limit} held by its ${environments === 1 ? "environment" : `${environments} environments`}`,
  },
  /**
   * `notConfigured`: the app has no address, which is all it knows. Each step names a fact the app
   * or the broker sets: the board route needs a `[threads]` section and the bearer token, and the
   * app reads both from the General settings' Fleet service form.
   */
  setup: {
    heading: "Connect to a Fleet service",
    intro: "Enter the address of a Fleet service whose config has a [threads] section and the token file on this Mac.",
  },
  /** Marks a board from `failed.last` wherever it shows. */
  readAt: (readAt: string) => `read at ${readAt}`,
  settings: {
    heading: "Fleet service",
    intro: "With live data, this app reads the board of the Fleet service at this address. It stores the path of the token file, never the token.",
    addressLabel: "Fleet service address",
    addressHint: "HTTPS address of a Fleet service with a [threads] section, or http://127.0.0.1 for a local service.",
    addressPlaceholder: "https://fleet.example.com",
    tokenLabel: "Token file",
    tokenHint: "Path to the bearer token file on this Mac. Only the path is saved.",
    tokenPlaceholder: "~/.config/fleet/token",
    browse: "Browse",
    save: "Test & Save",
    testing: "Testing…",
    saveAnyway: "Save anyway",
    remove: "Disconnect",
    testOk: (environments: number, held: number) =>
      `Verified: ${environments} ${environments === 1 ? "environment" : "environments"}, ${held} held.`,
    fixWithAgent: "Fix with agent",
    fixTitle: "Configure Fleet service",
    fixTooltip: "Send this connection state to a T3 Code agent",
  },
} as const;

/** The label of each request state the broker records. */
export function stateLabel(state: FleetRequestState): string {
  switch (state) {
    case "waiting":
      return "Waiting";
    case "held":
      return "Held";
    case "expired":
      return "Expired";
    case "finished":
      return "Finished";
    case "withdrawn":
      return "Withdrawn";
    case "ranLocally":
      return "Left to caller";
  }
}

/**
 * The word before a request's `environment`, or null for the machine icon alone. A word shows only
 * where every path to the state proves it. `finished` comes only from a `finish` with a child ID on
 * a held key (the rule lines in `FINISHED_RULES`), which the caller sends after T3 delivers the
 * child's terminal result. `held` proves only a grant, which T3 may never have received.
 * `expired`, `withdrawn` and `ranLocally` record that no child reported, none started, or Fleet does not know.
 */
export function placeLabel(state: FleetRequestState): string | null {
  switch (state) {
    case "finished":
      return "Went to";
    case "waiting":
    case "held":
    case "expired":
    case "withdrawn":
    case "ranLocally":
      return null;
  }
}

/** The lines of threads.rs that make `finished` mean a reported child: a test checks each stands. */
export const FINISHED_RULES = {
  /** A stored record is finished only with both an environment and a child. */
  state: "(Some(environment), Some(child)) => StoredState::Finished { environment, child },",
  /** In the `finish` arm, a child is taken only for a held key, in its own environment. */
  finish: "StoredState::Held { environment, .. } => (environment, None),",
} as const;

/**
 * Each verdict kind and the rule in `admit` (`crates/fleet-sched/src/core/threads.rs`) that is its
 * only source, as the condition on the line before its `return`. An earlier rule wins, so a label
 * says only that its own rule held. A test reads threads.rs and checks each rule still stands there.
 *
 * | Kind | Rule (threads.rs) | Label |
 * | --- | --- | --- |
 * | disabled | 160 `e.limit == 0` | Limit 0 |
 * | restricted | 163 the policy's projects lack the project | Project not in policy |
 * | missing | 166 no sample for the environment | No sample |
 * | stale | 169 sample dated after the broker's clock, or older than the stale limit | Sample not current |
 * | pressure | 172 sample's `healthy` is false, or its CPU use is over 100 | Sample unhealthy or CPU over 100% |
 * | noProject | 175 sample maps the project to nothing or to blank text | No project in sample |
 * | noModel | 178 sample's models lack provider/model | Model not in sample |
 * | providerLimit | fleet-wide active holds for the provider reach its limit, which may be 0 | Provider limit reached |
 * | hostFull | 181 holds on the policy host's environments reach its limit, which may be 0 | Shared limit reached |
 * | busy | 186 limit minus active minus held is 0 | Environment limit reached |
 * | cpu | 192 unused cores (by CPU use), less protected cores, per thread, less held, is 0 | Not enough CPU |
 * | memory | 196 free memory, less protected memory, per thread, less held, is 0 | Not enough memory |
 * | free | 199 the smallest of the four counts above | Free, N slots |
 */
export const VERDICT_RULES = {
  disabled: "if e.limit == 0 {",
  restricted: "if !e.projects.contains(i.project) {",
  missing: "let Some(s) = i.samples.get(id) else {",
  stale: "if s.at_ms > i.now || i.now - s.at_ms >= i.stale_ms {",
  pressure: "if !s.healthy || s.cpu_used_percent > 100 {",
  noProject: "if s.projects.get(i.project).is_none_or(|p| p.trim().is_empty()) {",
  noModel: 'if !s.models.contains(&format!("{}/{}", i.provider, i.model)) {',
  providerLimit: "if provider_free == Some(0) {",
  hostFull: "if host_free == 0 {",
  busy: "if room == 0 {",
  cpu: "if cpu == 0 {",
  memory: "if mem == 0 {",
  free: "Verdict::Free(room.min(host_free).min(cpu).min(mem))",
} as const satisfies Record<FleetVerdict["kind"], string>;

/** The label of each verdict the broker records for an environment in one decision. */
export function verdictLabel(verdict: FleetVerdict): string {
  switch (verdict.kind) {
    case "free":
      return `Free, ${verdict.slots} ${verdict.slots === 1 ? "slot" : "slots"}`;
    case "disabled":
      return "Limit 0";
    case "restricted":
      return "Project not in policy";
    case "missing":
      return "No sample";
    case "stale":
      return "Sample not current";
    case "pressure":
      return "Sample unhealthy or CPU over 100%";
    case "noProject":
      return "No project in sample";
    case "noModel":
      return "Model not in sample";
    case "providerLimit":
      return "Provider limit reached";
    case "hostFull":
      return "Shared limit reached";
    case "busy":
      return "Environment limit reached";
    case "cpu":
      return "Not enough CPU";
    case "memory":
      return "Not enough memory";
  }
}
