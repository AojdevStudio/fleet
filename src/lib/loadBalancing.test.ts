import fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { FleetBroker } from "../bindings/FleetBroker";
import { boards, ENVIRONMENTS } from "./loadBalancing.arbitrary";
import { boardModel, machineLine, shownBoard, sidebarText } from "./loadBalancing";

const RUNS = { numRuns: 300 };
const ADDRESS = "https://fleet.example.com";
const READ_AT = "2026-10-03T12:00:00Z";
/** Some environments map to a fictional machine, the rest stay IDs. */
const MACHINES = new Map([["env-a", { id: "ts:a", name: "studio" }], ["env-c", { id: "ts:c", name: "mac-mini-02" }]]);

/** The board as each state that has one carries it. */
const withBoard = boards.chain((b) =>
  fc.constantFrom<FleetBroker>(
    { state: "current", address: ADDRESS, read: { readAt: READ_AT, board: b } },
    { state: "failed", address: ADDRESS, error: "The Fleet service answered HTTP 500.", failedAt: "2026-10-03T12:05:00Z", last: { readAt: READ_AT, board: b } },
  ),
);

describe("the load balancing model, over any board", () => {
  it("counts each environment's holds exactly, and lists every environment that has one", () => {
    fc.assert(fc.property(boards, (b) => {
      const model = boardModel({ read: { readAt: READ_AT, board: b }, stale: false }, MACHINES);
      for (const slot of model.slots) {
        expect(slot.held).toBe(Object.values(b.holds).filter((e) => e === slot.place.environment).length);
      }
      for (const held of Object.values(b.holds)) expect(model.slots.map((s) => s.place.environment)).toContain(held);
      expect(new Set(model.slots.map((s) => s.place.environment)).size).toBe(model.slots.length);
    }), RUNS);
  });

  it("derives no count that is negative or more than the record holds", () => {
    fc.assert(fc.property(boards, (b) => {
      const model = boardModel({ read: { readAt: READ_AT, board: b }, stale: false }, MACHINES);
      const holds = Object.keys(b.holds).length;
      for (const slot of model.slots) {
        expect(slot.held).toBeGreaterThanOrEqual(0);
        expect(slot.held).toBeLessThanOrEqual(holds);
      }
      expect(model.slots.reduce((n, s) => n + s.held, 0)).toBe(holds);
      expect(model.requests).toHaveLength(b.requests.length);
      expect(model.totals).toEqual(b.totals);
      model.requests.forEach((r, i) => {
        expect(r.cells).toHaveLength(Object.keys(b.requests[i].verdicts).length);
        expect(r.cells.filter((c) => c.granted).length).toBeLessThanOrEqual(1);
      });
    }), RUNS);
  });

  it("counts each policy entry's shared holds as the holds on its environments, against its own limit", () => {
    fc.assert(fc.property(boards, (b) => {
      const model = boardModel({ read: { readAt: READ_AT, board: b }, stale: false }, MACHINES);
      expect(model.shared.map((s) => s.host)).toEqual(Object.keys(b.policy.hosts));
      for (const shared of model.shared) {
        const host = b.policy.hosts[shared.host];
        const mine = Object.values(b.holds).filter((e) => e in host.environments).length;
        expect(shared.held).toBe(mine);
        expect(shared.held).toBeGreaterThanOrEqual(0);
        expect(shared.limit).toBe(host.limit);
        expect(shared.environments).toBe(Object.keys(host.environments).length);
        // The same holds the environment rows count, summed over its environments.
        const rows = model.slots.filter((s) => s.place.environment in host.environments);
        expect(shared.held).toBe(rows.reduce((n, s) => n + s.held, 0));
      }
    }), RUNS);
  });

  it("shows the broker's held count in the sidebar, and its waiting count exactly when some request waits", () => {
    fc.assert(fc.property(boards, (b) => {
      const shown = sidebarText({ state: "current", address: ADDRESS, read: { readAt: READ_AT, board: b } });
      const [, held, waiting] = /^(\d+) held(?:, (\d+) waiting)?$/.exec(shown) ?? [];
      expect(Number(held), shown).toBe(b.totals.held);
      expect(waiting === undefined ? 0 : Number(waiting), shown).toBe(b.totals.waiting);
      expect(waiting === undefined || Number(waiting) > 0, shown).toBe(true);
    }), RUNS);
  });

  it("keeps every request's project and model whole, in the broker's order", () => {
    fc.assert(fc.property(boards, (b) => {
      const model = boardModel({ read: { readAt: READ_AT, board: b }, stale: false }, MACHINES);
      expect(model.requests.map((r) => [r.key, r.project, r.model])).toEqual(b.requests.map((r) => [r.key, r.project, r.model]));
    }), RUNS);
  });

  it("has an age exactly when the decision is not after the read, on the broker's clock", () => {
    fc.assert(fc.property(boards, (b) => {
      const model = boardModel({ read: { readAt: READ_AT, board: b }, stale: false }, MACHINES);
      model.requests.forEach((r, i) => {
        const decided = b.requests[i].decidedMs;
        expect(r.ageMs === null).toBe(decided > b.nowMs);
        if (r.ageMs !== null) expect(r.ageMs).toBe(b.nowMs - decided);
      });
    }), RUNS);
  });

  it("marks only the environment the broker granted, never a caller's own one", () => {
    fc.assert(fc.property(boards, (b) => {
      const model = boardModel({ read: { readAt: READ_AT, board: b }, stale: false }, MACHINES);
      model.requests.forEach((r, i) => {
        const record = b.requests[i];
        for (const c of r.cells) {
          expect(c.granted).toBe(record.state !== "ranLocally" && c.place.environment === record.environment);
        }
      });
    }), RUNS);
  });

  it("carries a failed read's last board with that board's own read time, marked stale", () => {
    fc.assert(fc.property(withBoard, fc.constantFrom(...ENVIRONMENTS), (broker, environment) => {
      const shown = shownBoard(broker);
      if (!shown) throw new Error(`no board for ${broker.state}`);
      const model = boardModel(shown, MACHINES);
      const line = machineLine(broker, environment);
      expect(model.readAt).toBe(READ_AT);
      expect(line?.readAt).toBe(READ_AT);
      expect(model.stale).toBe(broker.state === "failed");
      expect(line?.stale).toBe(broker.state === "failed");
      expect(line?.held).toBe(model.slots.find((s) => s.place.environment === environment)?.held ?? 0);
    }), RUNS);
  });

  it("shows no board while checking, when not set up, or after a failed read with none before it", () => {
    const none: FleetBroker[] = [
      { state: "notConfigured" },
      { state: "checking", address: ADDRESS },
      { state: "failed", address: ADDRESS, error: "The Fleet service answered HTTP 500.", failedAt: READ_AT, last: null },
    ];
    for (const broker of none) {
      expect(shownBoard(broker)).toBeNull();
      expect(machineLine(broker, "env-a")).toBeNull();
    }
  });
});
