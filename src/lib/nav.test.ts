import fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { FleetHostKind } from "../bindings/FleetHostKind";
import { HOST_KIND_META, HOST_KINDS } from "./hosts";
import { ALL_OPEN, filterNavView, findRunner, flattenNav, keepsArrowKeys, moveSelection, reconcileSelection, selectionId, showsAddMachine, type OpenGroups } from "./nav";
import { previewFleet } from "./preview";

const view = previewFleet();

const closed: OpenGroups = { ...ALL_OPEN, unlinked: false, pools: false };
const NUM_RUNS = Number(process.env.FC_NUM_RUNS) || 300;

describe("navigation search", () => {
  it("keeps matching runners under their parent and keyboard navigation within the results", () => {
    const filtered = filterNavView(view, "  STUDIO-1 ");
    expect(flattenNav(filtered, new Set(), ALL_OPEN).map((i) => selectionId(i.selection))).toEqual([
      "overview", "load-balancing", "projects", "runners", "queue", "moving", "retiring", "machine:ts:nStudio", "runner:gh:acme-demo:101",
    ]);
    expect(flattenNav(filterNavView(view, "spare"), new Set(), closed).map((i) => selectionId(i.selection)).at(-1)).toBe("add-machine");
    expect(view.machines.find((m) => m.id === "ts:nStudio")?.runners).toHaveLength(3);
  });

  it("finds personal descriptions and keeps all runners when their machine matches", () => {
    const personal = previewFleet();
    personal.machines.find((m) => m.id === "ts:nStudio")!.description = "Office closet, top shelf";
    const result = filterNavView(personal, "CLOSET");
    expect(result.machines.map((m) => [m.id, m.runners.length])).toEqual([["ts:nStudio", 3]]);
    // A tailnet device outside the inventory is not a machine, so it never matches.
    expect(filterNavView(view, "spare").machines).toEqual([]);
    expect(filterNavView(view, "no-such-runner").machines).toEqual([]);
    expect(filterNavView(view, " ")).toBe(view);
  });

  it("finds hosts by their kind", () => {
    const ids = (q: string) => filterNavView(view, q).machines.map((m) => m.id);
    expect(ids("node")).toEqual(["ts:nNode"]);
    expect(ids("Nodes")).toEqual(["ts:nNode"]);
    expect(ids("vps")).toEqual(["ts:nVps"]);
    expect(ids("STORAGE")).toEqual(["ts:nStorage"]);
    for (const kind of HOST_KINDS) {
      const found = filterNavView(view, HOST_KIND_META[kind].singular).machines.map((m) => m.id);
      expect(found).toEqual(expect.arrayContaining(view.machines.filter((m) => m.kind === kind).map((m) => m.id)));
    }
  });
});

describe("flattenNav", () => {
  it("lists the fleet pages, the CI pages, rollout views, hosts with their runners, then Add host", () => {
    const ids = flattenNav(view, new Set(), closed).map((i) => selectionId(i.selection));
    expect(ids.slice(0, 9)).toEqual(["overview", "load-balancing", "projects", "runners", "queue", "moving", "retiring", "machine:ts:nLinux", "runner:gh:acme-demo:301"]);
    // Without a rollout list the two views are left out.
    expect(flattenNav({ ...view, rollout: [] }, new Set(), closed).map((i) => selectionId(i.selection)).slice(0, 6))
      .toEqual(["overview", "load-balancing", "projects", "runners", "queue", "machine:ts:nLinux"]);
    // Runners declared in the inventory appear under their machine even without GitHub.
    expect(ids).toContain("runner:inv:mac-mini-03:mini-03-01");
    expect(ids).not.toContain("runner:gh:acme-demo:501"); // unlinked group is closed
    expect(ids).not.toContain("machine:ts:nSpare"); // tailnet devices are not machines
    expect(ids.at(-1)).toBe("add-machine");
    expect(flattenNav({ ...view, tailnetDevices: [] }, new Set(), closed).map((i) => selectionId(i.selection))).not.toContain("add-machine");
  });

  it("hides runners of collapsed machines and shows the open groups", () => {
    const ids = flattenNav(view, new Set(["ts:nLinux"]), { ...closed, unlinked: true }).map((i) => selectionId(i.selection));
    expect(ids).not.toContain("runner:gh:acme-demo:301");
    expect(ids).toContain("runner:gh:acme-demo:501");
    expect(ids).not.toContain("runner:gh:acme-demo:601");
    const pools = flattenNav(view, new Set(), { ...closed, pools: true }).map((i) => selectionId(i.selection));
    expect(pools.slice(-4)).toEqual(["machine:ts:nCiVm", "runner:gh:acme-demo:602", "runner:gh:acme-demo:601", "add-machine"]);
  });

  it("skips the rows of a folded group, and keeps Add host", () => {
    const folded: OpenGroups = { rollout: false, machines: false, nodes: false, vps: false, storage: false, runners: false, unlinked: true, pools: true };
    const ids = flattenNav(view, new Set(), folded).map((i) => selectionId(i.selection));
    expect(ids).toEqual(["overview", "load-balancing", "projects", "runners", "queue", "add-machine"]);
  });

  /**
   * For any open groups, folded machines and kinds: rows never repeat, each host shows only while
   * its kind's group is open and sits in `HOST_KINDS` order, pool and unlinked runners show only
   * inside an open Runners group after the runner VMs, and Add host is last whenever it shows.
   */
  it("keeps every row once and in group order", () => {
    const b = fc.boolean();
    const open = fc.record({ rollout: b, machines: b, nodes: b, vps: b, storage: b, runners: b, unlinked: b, pools: b });
    const kinds = fc.array(fc.constantFrom<FleetHostKind>(...HOST_KINDS), { minLength: view.machines.length, maxLength: view.machines.length });
    const folded = fc.subarray(view.machines.map((m) => m.id));
    const withDevices = fc.boolean();
    fc.assert(
      fc.property(open, kinds, folded, withDevices, (open, kinds, folded, withDevices) => {
        const v = { ...view, machines: view.machines.map((m, i) => ({ ...m, kind: kinds[i] })), tailnetDevices: withDevices ? view.tailnetDevices : [] };
        const items = flattenNav(v, new Set(folded), open);
        const ids = items.map((i) => selectionId(i.selection));
        expect(new Set(ids).size).toBe(ids.length);

        const shownHosts = v.machines.filter((m) => open[HOST_KIND_META[m.kind].group]).map((m) => `machine:${m.id}`);
        expect(ids.filter((id) => id.startsWith("machine:")).sort()).toEqual(shownHosts.sort());
        const kindOf = new Map(v.machines.map((m) => [m.id, m.kind]));
        const order = items.flatMap(({ selection: s }) => (s.kind === "machine" ? [HOST_KINDS.indexOf(kindOf.get(s.id)!)] : []));
        expect(order).toEqual([...order].sort((a, b) => a - b));

        const loose = [...(open.runners && open.pools ? v.poolRunners : []), ...(open.runners && open.unlinked ? v.unmatchedRunners : [])].map((r) => `runner:${r.key}`);
        const looseRows = items.filter((i) => i.selection.kind === "runner" && i.parent === undefined).map((i) => selectionId(i.selection));
        expect(looseRows).toEqual(loose);
        if (loose.length) expect(ids.indexOf(loose[0])).toBeGreaterThan(Math.max(...ids.map((id, n) => (id.startsWith("machine:") ? n : -1))));

        expect(ids.at(-1) === "add-machine").toBe(showsAddMachine(v));
      }),
      { numRuns: NUM_RUNS },
    );
  });
});

describe("moveSelection", () => {
  const items = flattenNav(view, new Set(), closed);
  it("steps and clamps", () => {
    expect(moveSelection(items, { kind: "overview" }, -1)).toEqual({ kind: "overview" });
    expect(moveSelection(items, { kind: "overview" }, 1)).toEqual({ kind: "load-balancing" });
    expect(moveSelection(items, { kind: "add-machine" }, 1)).toEqual({ kind: "add-machine" });
  });
});

describe("reconcileSelection", () => {
  it("keeps valid selections and falls back for vanished ones", () => {
    expect(reconcileSelection(view, { kind: "machine", id: "ts:nMini" })).toEqual({ kind: "machine", id: "ts:nMini" });
    expect(reconcileSelection(view, { kind: "machine", id: "ts:nSpare" })).toEqual({ kind: "overview" });
    expect(reconcileSelection(view, { kind: "add-machine" })).toEqual({ kind: "add-machine" });
    expect(reconcileSelection({ ...view, tailnetDevices: [] }, { kind: "add-machine" })).toEqual({ kind: "overview" });
    // After a failed Tailscale poll, also the first one, Add machine stays to say why it lists no devices.
    for (const available of [true, false]) {
      const failed = { ...view, tailnetDevices: [], tailnet: { ...view.tailnet, available, error: "Tailscale CLI failed" } };
      expect(reconcileSelection(failed, { kind: "add-machine" })).toEqual({ kind: "add-machine" });
      expect(flattenNav(failed, new Set(), closed).map((i) => selectionId(i.selection)).at(-1)).toBe("add-machine");
      // Without a loaded inventory nothing says which devices are new, so the row stays hidden.
      expect(reconcileSelection({ ...failed, plan: { ...failed.plan, organization: null } }, { kind: "add-machine" })).toEqual({ kind: "overview" });
    }
    // With MagicDNS off, Add machine stays to say why it offers nothing.
    const noMagic = { ...view, tailnetDevices: [], tailnet: { ...view.tailnet, available: true, error: null, magicDns: false } };
    expect(reconcileSelection(noMagic, { kind: "add-machine" })).toEqual({ kind: "add-machine" });
    expect(flattenNav(noMagic, new Set(), closed).map((i) => selectionId(i.selection)).at(-1)).toBe("add-machine");
    expect(reconcileSelection(view, { kind: "machine", id: "gone" })).toEqual({ kind: "overview" });
    expect(reconcileSelection(view, { kind: "runner", key: "gh:acme-demo:501" })).toEqual({ kind: "runner", key: "gh:acme-demo:501" });
    expect(reconcileSelection(view, { kind: "runner", key: "gone" })).toEqual({ kind: "overview" });
  });

  it("finds runners on machines and those not linked to one", () => {
    expect(findRunner(view, "gh:acme-demo:101")?.name).toBe("studio-1");
    expect(findRunner(view, "gh:acme-demo:501")?.name).toBe("cloud-gpu-1");
  });
});

/** A stand-in element: a tag, its attributes and a parent, with `closest` over tag and `[attribute]` selectors. */
function fakeElement(tag: string, attrs: string[] = [], parent: unknown = null): EventTarget {
  const el = {
    tag, attrs, parent,
    closest(selector: string): unknown {
      const matches = selector.split(",").map((s) => s.trim()).some((s) => s === tag || attrs.includes(s.replace(/^\[|\]$/g, "")));
      return matches ? el : (parent as { closest?: (s: string) => unknown } | null)?.closest?.(selector) ?? null;
    },
  };
  return el as unknown as EventTarget;
}

describe("keepsArrowKeys", () => {
  it("lets text fields and scrolling job columns keep arrow keys, and the sidebar take them elsewhere", () => {
    const column = fakeElement("div", ["data-arrow-scroll"]);
    expect(keepsArrowKeys(column)).toBe(true);
    expect(keepsArrowKeys(fakeElement("button", [], column))).toBe(true);
    expect(keepsArrowKeys(fakeElement("input"))).toBe(true);
    expect(keepsArrowKeys(fakeElement("textarea"))).toBe(true);
    expect(keepsArrowKeys(fakeElement("button", [], fakeElement("div")))).toBe(false);
    expect(keepsArrowKeys(null)).toBe(false);
    expect(keepsArrowKeys({} as EventTarget)).toBe(false);
  });
});
