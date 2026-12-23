
import * as FleetConfigProvider from "effect/ConfigProvider";
// What an agent reads before its first delegate, so "another machine" reaches Fleet instead of its own pick.
const hintOf = (a: Laptop) => a.call("orchestrator_capabilities", {}).pipe(Effect.map(reply => {
  expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
  return (reply.structuredContent as { placement?: string }).placement;
}));

it.live("Fleet's hint names the fields that turn placement off, and a delegate that follows it is placed", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { a, launches } = yield* laptopWith(list);
    const hint = yield* hintOf(a);
    for (const field of ["isolation", "target.environmentId", "target.projectId", "'review'", "placementKey", "remoteChild"]) expect(hint).toContain(field);
    const reply = yield* a.call("delegate_task", { task: "Review this code. Change nothing.", role: "review", title: "Review", clientRequestId: crypto.randomUUID() });
    expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
    const placed = reply.structuredContent as { taskId: NodeId; placementKey?: string };
    expect(placed.placementKey, "the agent cannot tell that it was placed").toBeDefined();
    yield* Queue.take(launches);
    expect((yield* taskOf(a, placed.taskId)).childThreadId, "it ran here").toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet's hint is true for a delegate that stays here: its result has no placementKey", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 1; laptopCpu = 0.1;
    yield* Effect.addFinalizer(() => Effect.sync(() => { peerCpu = 0.1; laptopCpu = 1; }));
    const { a } = yield* laptopWith(yield* peers(["east"]));
    expect(yield* hintOf(a)).toBeDefined();
    const reply = yield* a.call("delegate_task", { task: "Review this code. Change nothing.", role: "review", clientRequestId: crypto.randomUUID() });
    expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
    const kept = reply.structuredContent as { childThreadId: string | null; placementKey?: string };
    expect(kept.placementKey).toBeUndefined();
    expect(kept.childThreadId).not.toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

for (const [why, stamp, projects] of [
  ["its link is below full access", { linkOrigin: { ...fullAccess, access: "auto" } }, undefined],
  ["it is a placed child itself", { linkOrigin: fullAccess, delegatedFrom: child }, undefined],
  ["its project is not placed", {}, "github.com/acme/other"],
  ["placement is off", {}, ""],
] as const)
  it.live(`Fleet gives a parent no hint when ${why}`, () =>
    Effect.scoped(Effect.gen(function* () {
      yield* Effect.addFinalizer(() => Effect.sync(() => { parentStamp = {}; }));
      parentStamp = stamp;
      const { a } = yield* laptopWith(yield* peers(["east"]));
      expect(yield* hintOf(a)).toBeUndefined();
    }).pipe(
      Effect.provide(NodeHttpServer.layerTest),
      Effect.provide(FleetConfigProvider.layer(FleetConfigProvider.fromEnv({ env: { ...process.env, ...(projects === undefined ? {} : { T3_FLEET_PROJECTS: projects }) } as Record<string, string> }))),
    )), 30000,
  );
