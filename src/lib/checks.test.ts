import fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { FleetCheckResult } from "../bindings/FleetCheckResult";
import type { FleetMachineChecks } from "../bindings/FleetMachineChecks";
import type { SlopalyticsMachine } from "../bindings/SlopalyticsMachine";
import { checksSummary, machineCards, shownCheck } from "./checks";
import { previewFleet } from "./preview";

const NOW = Date.parse("2026-03-01T10:00:00Z");
const MINUTE = 60_000;
const states = ["clean", "found", "partlyRead", "unknown", "stale", "denied", "unavailable"] as const;

const result = fc.record({
  state: fc.constantFrom(...states),
  detail: fc.constantFrom("", "disk full"),
  ageMinutes: fc.integer({ min: -600, max: 6000 }),
  unread: fc.nat(3),
}).map(({ ageMinutes, ...r }): FleetCheckResult & { ageMinutes: number } => ({ ...r, ageMinutes, at: new Date(NOW - ageMinutes * MINUTE).toISOString() }));

describe("shownCheck", () => {
  it("shows a filled green dot only for a clean result from the last 30 minutes", () => {
    fc.assert(fc.property(fc.constantFrom("health", "config"), result, (kind, r) => {
      const s = shownCheck(kind as "health" | "config", r, NOW);
      const green = s.tone === "ok" || s.label === "Healthy" || s.label === "Match";
      expect(green).toBe(r.state === "clean" && r.ageMinutes <= 30 && r.ageMinutes >= -2);
      if (!green && r.detail) expect(s.reason).not.toBeNull();
    }), { numRuns: 400 });
  });

  it("keeps a refusal at any age, and names what an old result was", () => {
    fc.assert(fc.property(result, (r) => {
      const s = shownCheck("health", r, NOW);
      if (r.state === "denied") expect(s.label).toBe("Denied");
      else if (r.ageMinutes > 30 && r.state !== "stale") {
        expect(s.label).toBe("Stale");
        expect(s.reason).toMatch(/^Last read “(healthy|fault|unknown|unavailable)” /);
      }
    }), { numRuns: 400 });
  });

  it("calls no result missing, and unread facts no match", () => {
    expect(shownCheck("health", null, NOW).label).toBe("Missing");
    const unread = shownCheck("config", { state: "partlyRead", detail: "push not read", at: new Date(NOW).toISOString(), unread: 1 }, NOW);
    expect(unread).toMatchObject({ label: "Not fully read", hollow: true, reason: "No drift found. 1 fact not read: push not read" });
    const old = { state: "partlyRead", detail: "unknown push not read", at: new Date(NOW - 60 * MINUTE).toISOString(), unread: 1 } as const;
    expect(shownCheck("config", old, NOW).reason).toBe("Last read “not fully read” 1h ago. push not read");
  });
});

describe("machineCards", () => {
  const { machines } = previewFleet();
  const answer = (name: string): FleetMachineChecks => ({ name, health: null, config: null });
  const names = [...machines.map((m) => m.desired!.host.id), ...machines.map((m) => m.desired!.host.id.toUpperCase()), "stranger", "another"];

  it("shows every host and every answer exactly once, and never one machine's answer on another", () => {
    fc.assert(fc.property(fc.uniqueArray(fc.constantFrom(...names)), fc.subarray(machines), (asked, hosts) => {
      const answers = asked.map(answer);
      const cards = machineCards(hosts, answers);
      expect(cards.flatMap((c) => c.machine ?? []).map((m) => m.id).sort()).toEqual(hosts.map((m) => m.id).sort());
      expect(cards.flatMap((c) => c.checks ?? []).map((c) => c.name).sort()).toEqual([...asked].sort());
      for (const c of cards) if (c.machine && c.checks) expect(c.checks.name.toLowerCase()).toBe(c.machine.desired!.host.id.toLowerCase());
    }), { numRuns: 300 });
  });

  it("matches a host by the name the inventory gives it in Slopalytics", () => {
    const m = machines[0]!;
    // The type lists real names, so a fictional one needs the cast.
    const slopalytics = "stats-name" as SlopalyticsMachine;
    const named = { ...m, desired: { ...m.desired!, host: { ...m.desired!.host, slopalytics } } };
    expect(machineCards([named], [answer("stats-name")])).toHaveLength(1);
  });

  it("never takes part of an IP address for a name", () => {
    const m = machines[0]!;
    for (const [tailnet, name] of [["100.64.0.7", "100"], ["fd7a:115c::1", "fd7a:115c::1"]] as const) {
      const byAddress = { ...m, desired: { ...m.desired!, host: { ...m.desired!.host, tailnet } } };
      expect(machineCards([byAddress], [answer(name)])).toHaveLength(2);
    }
  });

  it("matches a host by its short tailnet name", () => {
    const m = machines.find((x) => x.tailnet)!;
    const renamed = { ...m, tailnet: { ...m.tailnet!, dnsName: "other-name.demo.ts.net" } };
    expect(machineCards([renamed], [answer("other-name")])).toMatchObject([{ machine: { id: m.id }, checks: { name: "other-name" } }]);
  });

  it("gives an answer that fits two hosts its own card", () => {
    const m = machines[0]!;
    const cards = machineCards([m, { ...m, id: "twin" }], [answer(m.desired!.host.id)]);
    expect(cards.map((c) => [c.machine?.id ?? null, c.checks !== null])).toEqual([[null, true], [m.id, false], ["twin", false]]);
  });

  const card = (name: string, health: FleetCheckResult["state"], config: FleetCheckResult["state"], ageMinutes = 0): FleetMachineChecks => {
    const row = (state: FleetCheckResult["state"]) => ({ state, detail: "x", at: new Date(NOW - ageMinutes * MINUTE).toISOString(), unread: 1 });
    return { name, health: row(health), config: row(config) };
  };
  const summary = (...answers: FleetMachineChecks[]) => checksSummary(machineCards([], answers), NOW);

  it("counts healthy, faulty and unknown machines, then drift", () => {
    expect(summary(card("a", "clean", "found"), card("b", "unknown", "clean"), card("c", "found", "clean"), card("d", "denied", "clean")))
      .toBe("4 machines · 1 healthy · 1 fault · 2 not known · 1 drift");
  });

  it("says there is no drift only when every configuration was read in full just now", () => {
    expect(summary(card("a", "clean", "clean"))).toBe("1 machine · 1 healthy · no drift");
    expect(summary(card("a", "clean", "partlyRead"))).toBe("1 machine · 1 healthy · 1 config not fully read");
    expect(summary(card("a", "found", "found", 300))).toBe("1 machine · 1 not known · 1 old fault · 1 old drift · 1 config not fully read");
    expect(checksSummary(machineCards(machines, []), NOW)).toMatch(new RegExp(` · ${machines.length} configs not fully read$`));
  });
});
