import fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { FleetHostKind } from "../bindings/FleetHostKind";
import type { FleetSummary } from "../bindings/FleetSummary";
import { HOST_KIND_META, HOST_KINDS, fleetCountSummary, hostsByKind } from "./hosts";
import { previewFleet } from "./preview";

const NUM_RUNS = Number(process.env.FC_NUM_RUNS) || 300;
const view = previewFleet();
const kind = fc.constantFrom<FleetHostKind>(...HOST_KINDS);

describe("hostsByKind", () => {
  it("splits hosts into disjoint lists that keep every host once, in order", () => {
    fc.assert(
      fc.property(fc.array(fc.tuple(fc.constantFrom(...view.machines), kind), { maxLength: 30 }), (picks) => {
        const machines = picks.map(([m, k], i) => ({ ...m, id: `${m.id}#${i}`, kind: k }));
        const byKind = hostsByKind(machines);
        for (const k of HOST_KINDS) {
          expect(byKind[k]).toEqual(machines.filter((m) => m.kind === k));
        }
        expect(HOST_KINDS.reduce((n, k) => n + byKind[k].length, 0)).toBe(machines.length);
      }),
      { numRuns: NUM_RUNS },
    );
  });
});

describe("fleetCountSummary", () => {
  it("names each kind the fleet has once, in order, then its runners", () => {
    const count = fc.nat({ max: 40 });
    fc.assert(
      fc.property(fc.record({ machine: count, node: count, vps: count, storage: count, runner: count }), count, (hostsByKind, runners) => {
        const summary: FleetSummary = { ...view.summary, hostsByKind, runners, machines: HOST_KINDS.reduce((n, k) => n + hostsByKind[k], 0) };
        const parts = fleetCountSummary(summary).split(", ");
        const present = HOST_KINDS.filter((k) => hostsByKind[k] > 0);
        expect(parts.slice(0, -1)).toEqual(present.length ? present.map((k) => HOST_KIND_META[k].count(hostsByKind[k])) : ["0 machines"]);
        expect(parts.at(-1)).toMatch(hostsByKind.runner > 0 ? new RegExp(`^${runners} CI runners?$`) : new RegExp(`^${runners} runners?$`));
      }),
      { numRuns: NUM_RUNS },
    );
  });

  it("reads like the demo fleet", () => {
    expect(fleetCountSummary(view.summary)).toBe("6 machines, 1 node, 1 VPS, 1 storage, 1 runner VM, 11 CI runners");
  });
});
