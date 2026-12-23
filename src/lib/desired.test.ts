import fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { ChangeRequest } from "../bindings/ChangeRequest";
import type { DesiredRunnerRole } from "../bindings/DesiredRunnerRole";
import type { FleetPlanAction } from "../bindings/FleetPlanAction";
import type { FleetPlanItem } from "../bindings/FleetPlanItem";
import type { RunnerActivity } from "../bindings/RunnerActivity";
import type { RunnerView } from "../bindings/RunnerView";
import { actionLabel, changeOffReason, driftText, groupByStem, hasLogs, isBuiltinLabel, labelDiff, machineNeedsChanges, requestTargetsMachine, requestTargetsRunner, roleLabel, runnerActions } from "./desired";
import { previewFleet } from "./preview";

const NUM_RUNS = Number(process.env.FC_NUM_RUNS) || 300;
const view = previewFleet();
const machine = (name: string) => view.machines.find((m) => m.displayName === name)!;
const runner = (name: string) => view.machines.flatMap((m) => m.runners).find((r) => r.name === name)!;

const ALL_ACTIONS: FleetPlanAction[] = [
  "install",
  "reconcile-labels",
  "assign-group",
  "start-service",
  "retire-legacy",
  "decommission",
  "no-change",
  "restart",
  "inspect",
  "inspect-offline",
  "inspect-group",
  "preserve-legacy",
  "preserve-service",
  "preserve-decommission",
  "repair-registration",
  "recover-local",
  "harden-group",
];

const APPLY_ACTIONS = new Set<FleetPlanAction>(["install", "reconcile-labels", "assign-group", "start-service"]);

const arbPlanItem = (host: string, name: string): fc.Arbitrary<FleetPlanItem> =>
  fc.record({
    action: fc.constantFrom(...ALL_ACTIONS),
    blocked: fc.boolean(),
  }).map(({ action, blocked }) => ({
    action,
    apply: APPLY_ACTIONS.has(action),
    host,
    runner: name,
    reason: "reason",
    command: null,
    blocked,
  }));

const arbRole: fc.Arbitrary<DesiredRunnerRole> = fc.oneof(
  fc.constant({ kind: "declared" } as const),
  fc.constant({ kind: "decommission" } as const),
  fc.constant({ kind: "undeclared" } as const),
  fc.constantFrom("studio-1", "studio-2", "mini-01").map((replacedBy) => ({ kind: "legacy" as const, replacedBy })),
);

const arbActivity: fc.Arbitrary<RunnerActivity> = fc.oneof(
  fc.constant({ kind: "busy", since: null } as const),
  fc.constant({ kind: "idle" } as const),
  fc.constant({ kind: "offline" } as const),
  fc.constant({ kind: "unknown" } as const),
);

describe("desired properties", () => {
  it("runnerActions obeys role, plan-gating, busy-safety, and disabled-reason invariants", () => {
    const baseRunner = structuredClone(runner("studio-2"));
    fc.assert(
      fc.property(
        arbRole,
        arbActivity,
        fc.option(fc.constantFrom("active", "running", "stopped", "missing", "unknown"), { nil: null }),
        fc.option(fc.boolean(), { nil: null }),
        fc.array(arbPlanItem("studio", "studio-2"), { maxLength: 4 }),
        fc.boolean(),
        (role, activity, serviceState, statusBusy, plan, watched) => {
          const candidate: RunnerView = {
            ...baseRunner,
            activity,
            desired: {
              hostId: "studio",
              role,
              desiredLabels: ["fleet", "macos-build"],
              watched,
              status: serviceState == null && statusBusy == null ? null : {
                runner: "studio-2",
                host: "studio",
                githubState: "online",
                serviceState,
                busy: statusBusy,
                version: null,
                drift: "in sync",
                desired: role.kind === "declared",
              },
              plan,
            },
          };

          const actions = runnerActions(candidate);
          const applyItem = plan.find((i) => !i.blocked && i.apply);
          const hasApply = actions.some((a) => a.request.kind === "apply");
          expect(hasApply).toBe(role.kind === "declared" && applyItem !== undefined);
          if (hasApply && applyItem) {
            expect(actions.find((a) => a.request.kind === "apply")?.label).toBe(actionLabel(applyItem.action));
          }

          const hasRetire = actions.some((a) => a.request.kind === "retire");
          expect(hasRetire).toBe(role.kind === "legacy" && plan.some((i) => i.action === "retire-legacy" && !i.blocked));
          if (hasRetire && role.kind === "legacy") {
            expect(actions.find((a) => a.request.kind === "retire")?.request).toEqual({
              kind: "retire",
              host: "studio",
              runner: role.replacedBy,
            });
          }

          const hasDecom = actions.some((a) => a.request.kind === "decommission");
          expect(hasDecom).toBe(role.kind === "decommission" && plan.some((i) => i.action === "decommission" && !i.blocked));

          const serviceReady = serviceState != null && serviceState !== "missing" && serviceState !== "unknown";
          const idle = statusBusy === false && activity.kind !== "busy";
          const hasRestart = actions.some((a) => a.request.kind === "restart");
          expect(hasRestart).toBe(!watched && serviceReady && role.kind !== "decommission" && role.kind !== "undeclared" && idle);

          expect(hasLogs(candidate)).toBe(!watched && serviceReady && role.kind !== "undeclared");

          for (const action of actions) {
            expect(action.disabled).toBe(changeOffReason(action.request.kind));
          }
        },
      ),
      { numRuns: NUM_RUNS },
    );
  });

  it("labelDiff classifies every desired and non-builtin actual label without leaking builtins", () => {
    const labelPool = fc.constantFrom(
      "fleet", "macos-build", "xcode", "extra", "custom",
      "self-hosted", "Self-Hosted", "macOS", "LINUX", "Windows", "X64", "ARM64", "arm",
    );
    const baseRunner = structuredClone(runner("mini-02"));
    fc.assert(
      fc.property(
        fc.uniqueArray(fc.constantFrom("fleet", "macos-build", "xcode", "gpu"), { maxLength: 4 }),
        fc.uniqueArray(labelPool, { maxLength: 8 }),
        (desiredLabels, actualLabels) => {
          const candidate: RunnerView = {
            ...baseRunner,
            github: { ...baseRunner.github!, labels: actualLabels },
            desired: { ...baseRunner.desired!, desiredLabels },
          };
          const diff = labelDiff(candidate);
          for (const entry of diff) {
            if (entry.state === "extra") {
              expect(isBuiltinLabel(entry.label)).toBe(false);
              expect(desiredLabels).not.toContain(entry.label);
              expect(actualLabels).toContain(entry.label);
            } else if (entry.state === "ok") {
              expect(desiredLabels).toContain(entry.label);
              expect(actualLabels).toContain(entry.label);
            } else {
              expect(desiredLabels).toContain(entry.label);
              expect(actualLabels).not.toContain(entry.label);
            }
          }
          expect(diff.filter((d) => d.state !== "extra").map((d) => d.label)).toEqual(desiredLabels);
        },
      ),
      { numRuns: NUM_RUNS },
    );
  });

  it("groupByStem partitions runners without loss, sorts largest-first, and preserves count bounds", () => {
    const template = view.unmatchedRunners[0];
    const arbRunner = fc.record({
      stem: fc.constantFrom("depot", "cloud-gpu", "solo", "arm-box"),
      suffix: fc.option(fc.constantFrom("1", "a1", "b2", "03"), { nil: null }),
      activity: arbActivity,
      connected: fc.constantFrom("yes" as const, "no" as const, "unknown" as const),
    });
    fc.assert(
      fc.property(fc.array(arbRunner, { maxLength: 15 }), (specs) => {
        const runners: RunnerView[] = specs.map((s, idx) => ({
          ...template,
          key: `k:${idx}`,
          name: s.suffix ? `${s.stem}-${s.suffix}` : s.stem,
          activity: s.activity,
          connected: s.connected,
        }));
        const groups = groupByStem(runners);
        const flatKeys = groups.flatMap((g) => g.runners.map((r) => r.key));
        expect(flatKeys.length).toBe(runners.length);
        expect(new Set(flatKeys)).toEqual(new Set(runners.map((r) => r.key)));

        for (let i = 0; i < groups.length; i++) {
          const g = groups[i];
          expect(g.busy).toBeGreaterThanOrEqual(0);
          expect(g.online).toBeGreaterThanOrEqual(g.busy);
          expect(g.runners.length).toBeGreaterThanOrEqual(g.online);
          if (g.runners.length === 1) {
            expect(g.name).toBe(g.runners[0].name);
          } else if (/^.+[-_][^-_]+$/.test(g.runners[0].name)) {
            expect(g.name.endsWith("-*")).toBe(true);
          } else {
            expect(g.name).toBe(g.runners[0].name);
          }
          if (i > 0) {
            const prev = groups[i - 1];
            const validOrder = prev.runners.length > g.runners.length
              || (prev.runners.length === g.runners.length && prev.name.localeCompare(g.name) <= 0);
            expect(validOrder).toBe(true);
          }
        }
      }),
      { numRuns: NUM_RUNS },
    );
  });

  it("requestTargetsRunner and requestTargetsMachine match exact host/runner/legacy scope", () => {
    const hosts = ["studio", "mac-mini-02", "build-linux-01"];
    const names = ["studio-1", "studio-2", "Studio-Old-2", "mini-02", "linux-01-b"];
    const arbRequest: fc.Arbitrary<ChangeRequest> = fc.oneof(
      fc.record({ kind: fc.constant("apply" as const), host: fc.constantFrom(...hosts), runner: fc.option(fc.constantFrom(...names), { nil: null }) }),
      fc.record({ kind: fc.constant("retire" as const), host: fc.constantFrom(...hosts), runner: fc.constantFrom(...names) }),
      fc.record({ kind: fc.constant("decommission" as const), host: fc.constantFrom(...hosts), runner: fc.constantFrom(...names) }),
      fc.record({ kind: fc.constant("restart" as const), runner: fc.constantFrom(...names) }),
    );
    // A runner of another account linked by label can share a declared runner's name.
    const labelTwin = (r: RunnerView): RunnerView => ({ ...r, key: `${r.key}:twin`, desired: r.desired && { ...r.desired, role: { kind: "undeclared" } } });
    const machines = view.machines.map((m) => ({ ...m, runners: [...m.runners, ...m.runners.map(labelTwin)] }));
    const allRunners = machines.flatMap((m) => m.runners);
    // A restart names an inventory runner, so a runner linked only by label is never its target.
    const restarts = (name: string, r: RunnerView) =>
      name === r.name && !!r.desired && r.desired.role.kind !== "undeclared";
    fc.assert(
      fc.property(
        arbRequest,
        fc.constantFrom(...allRunners),
        fc.constantFrom(...machines),
        (req, r, m) => {
          const hitsRunner = requestTargetsRunner(req, r);
          const hitsMachine = requestTargetsMachine(req, m);
          if (req.kind === "restart") {
            expect(hitsRunner).toBe(restarts(req.runner, r));
            expect(hitsMachine).toBe(m.runners.some((x) => restarts(req.runner, x)));
          } else {
            expect(hitsMachine).toBe(!!m.desired && m.desired.host.id === req.host);
            if (!r.desired || r.desired.hostId !== req.host) {
              expect(hitsRunner).toBe(false);
            } else if (req.kind === "apply") {
              expect(hitsRunner).toBe(req.runner == null || req.runner === r.name);
            } else if (req.kind === "decommission") {
              expect(hitsRunner).toBe(req.runner === r.name);
            } else {
              expect(hitsRunner).toBe(
                req.runner === r.name || (r.desired.role.kind === "legacy" && r.desired.role.replacedBy === req.runner),
              );
            }
          }
        },
      ),
      { numRuns: NUM_RUNS },
    );
  });
});

describe("desired demo-fixture smoke checks", () => {
  it("turns off apply, retire and decommission with a reason, but not restart", () => {
    expect(changeOffReason("apply")).toBe("Apply is turned off until the desired-state rewrite. The dashboard only reads runners for now.");
    expect(changeOffReason("decommission")).toContain("Decommission is turned off");
    expect(changeOffReason("restart")).toBeUndefined();
    expect(runnerActions(runner("Studio-Old-2")).find((a) => a.label === "Restart")?.disabled).toBeUndefined();
  });

  it("describes roles, drift, and machines needing changes", () => {
    expect(roleLabel(runner("Studio-Old-2").desired!.role)).toBe("Legacy runner, replaced by studio-2");
    expect(driftText(runner("studio-2"))).toBeNull();
    expect(driftText(runner("mini-03-01"))).toBe("host unavailable");
    expect(driftText(runner("win-builder"))).toBe("host unavailable");
    expect(machineNeedsChanges(machine("mac-mini-02"))).toBe(true);
    expect(machineNeedsChanges(machine("win-builder"))).toBe(true); // couldn't be read
    // An SSH failure cannot establish that the runner is missing.
    expect(runnerActions(runner("mini-03-01"))).toEqual([]);
  });
});
