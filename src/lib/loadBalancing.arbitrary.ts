/** Boards shaped like the broker's, over four fictional environments, for the property tests. */
import fc from "fast-check";
import type { FleetBoard } from "../bindings/FleetBoard";
import type { FleetBoardRequest } from "../bindings/FleetBoardRequest";
import type { FleetRequestState } from "../bindings/FleetRequestState";
import type { FleetThreadHost } from "../bindings/FleetThreadHost";
import type { FleetVerdict } from "../bindings/FleetVerdict";

/** Two IDs share a long prefix, so a view that cuts an ID short shows them alike. */
export const ENVIRONMENTS = ["env-a", "env-shared-prefix-0123456789abcdef-1", "env-c", "env-shared-prefix-0123456789abcdef-2"] as const;

/** Compiles only when `List` names every member of `All`. */
type Complete<All, List extends readonly All[]> = [Exclude<All, List[number]>] extends [never] ? true : false;
type Assert<T extends true> = T;

export const STATES = ["waiting", "held", "expired", "finished", "withdrawn", "ranLocally"] as const satisfies readonly FleetRequestState[];
export type StatesComplete = Assert<Complete<FleetRequestState, typeof STATES>>;

type PlainKind = Exclude<FleetVerdict["kind"], "free">;
export const PLAIN_KINDS = [
  "disabled", "restricted", "missing", "stale", "pressure", "noProject", "noModel", "providerLimit", "hostFull", "busy", "cpu", "memory",
] as const satisfies readonly PlainKind[];
export type PlainKindsComplete = Assert<Complete<PlainKind, typeof PLAIN_KINDS>>;

export const verdict: fc.Arbitrary<FleetVerdict> = fc.oneof(
  fc.nat({ max: 5 }).map((slots): FleetVerdict => ({ kind: "free", slots })),
  fc.constantFrom(...PLAIN_KINDS).map((kind): FleetVerdict => ({ kind })),
);

/** Project and model text, long enough that a shortened display would lose some of it. */
const letters = fc.constantFrom(..."abcXYZ019./-_:@ ");
export const words = fc.oneof(fc.string({ unit: letters, minLength: 1 }), fc.string({ unit: letters, minLength: 60, maxLength: 120 }));

const environment = fc.constantFrom(...ENVIRONMENTS);

const request = fc.record({
  project: words,
  model: words,
  state: fc.constantFrom(...STATES),
  environment: fc.option(environment, { nil: null }),
  /** How long before the read it was decided. Negative is after the read. */
  before: fc.integer({ min: -120_000, max: 7 * 24 * 3_600_000 }),
  verdicts: fc.dictionary(environment, verdict, { maxKeys: 4 }),
});

export const board: fc.Arbitrary<FleetBoard> = fc
  .record({
    nowMs: fc.integer({ min: 1_000_000_000_000, max: 2_000_000_000_000 }),
    inPolicy: fc.subarray([...ENVIRONMENTS]),
    limits: fc.array(fc.nat({ max: 4 }), { minLength: 4, maxLength: 4 }),
    hostLimits: fc.array(fc.nat({ max: 4 }), { minLength: 2, maxLength: 2 }),
    holds: fc.dictionary(fc.stringMatching(/^k[0-9a-z]{1,6}$/), environment, { maxKeys: 12 }),
    requests: fc.array(request, { maxLength: 50 }),
    futureDated: fc.nat({ max: 3 }),
  })
  .map(({ nowMs, inPolicy, limits, hostLimits, holds, requests, futureDated }) => {
    const hosts: Record<string, FleetThreadHost> = {};
    inPolicy.forEach((id, i) => {
      const host = (hosts[`h-${i % 2}`] ??= { limit: hostLimits[i % 2], environments: {} });
      host.environments[id] = { limit: limits[i], protectCores: 0, protectMb: 0, projects: [] };
    });
    const listed: FleetBoardRequest[] = requests.map((r, i) => ({
      key: `parent/req-${i}`,
      project: r.project,
      model: r.model,
      state: r.state,
      environment: r.environment,
      decidedMs: nowMs - r.before,
      verdicts: r.verdicts,
    }));
    const count = (state: FleetRequestState) => listed.filter((r) => r.state === state).length;
    return {
      nowMs,
      clockSkewMs: 0,
      policy: {
        coresPerThread: 1,
        mbPerThread: 1000,
        holdTtlMs: 1_800_000,
        maxClockSkewMs: 60_000,
        providers: {},
        hosts,
      },
      holds,
      providers: [],
      totals: {
        requests: listed.length + futureDated,
        waiting: count("waiting"),
        held: count("held"),
        expired: count("expired"),
        finished: count("finished"),
        withdrawn: count("withdrawn"),
        ranLocally: count("ranLocally"),
        futureDated,
      },
      requests: listed,
    };
  });

/** A board whose holds and totals follow from its requests, as one broker snapshot gives them. */
export const consistentBoard: fc.Arbitrary<FleetBoard> = board.map((b) => {
  const count = (state: FleetRequestState) => b.requests.filter((r) => r.state === state).length;
  return {
    ...b,
    holds: Object.fromEntries(b.requests.flatMap((r) => (r.state === "held" && r.environment !== null ? [[r.key, r.environment] as const] : []))),
    totals: {
      requests: b.requests.length,
      waiting: count("waiting"),
      held: count("held"),
      expired: count("expired"),
      finished: count("finished"),
      withdrawn: count("withdrawn"),
      ranLocally: count("ranLocally"),
      futureDated: b.requests.filter((r) => r.decidedMs > b.nowMs).length,
    },
  };
});

/** Independent parts, or a consistent board. */
export const boards = fc.oneof(board, consistentBoard);
