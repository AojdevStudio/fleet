
import * as FleetConfigProvider from "effect/ConfigProvider";
// What an agent reads when it looks for another machine, so "another machine" reaches Fleet instead of its own pick.
const hintOf = (a: Laptop) => a.call("t3_environment_links", {}).pipe(Effect.map(reply => {
  expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
  return (reply.structuredContent as { placement?: string }).placement;
}));

it.live("Fleet places a delegate that follows the hint, and the finished task names the machine", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { a, launches } = yield* laptopWith(list);
    const hint = yield* hintOf(a);
    const key = crypto.randomUUID();
    for (const field of ["anotherMachine", "isolation", "target.environmentId", "target.projectId", "'review'", "remoteChild", "childThreadId"]) expect(hint).toContain(field);
    const reply = yield* a.call("delegate_task", { task: "Review this code. Change nothing.", role: "review", anotherMachine: true, title: "Review", clientRequestId: key });
    expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
    const { taskId } = reply.structuredContent as { taskId: NodeId };
    yield* Queue.take(launches).pipe(Effect.timeout("5 seconds"));
    const east = list[0]!.thread;
    yield* Ref.set(east.reply, "Confirmed terminal result");
    yield* Ref.set(east.status, "completed");
    yield* Deferred.succeed(east.finished, undefined);
    expect(yield* taskResult(a, taskId)).toMatchObject({ status: "completed" });
    const status = yield* a.call("task_status", { taskId });
    expect(status.structuredContent).toMatchObject({ childThreadId: null, remoteChild: { environmentId: "environment-east" } });
    expect((yield* settleTo(key, ["finished"])).body.state).toBe("finished");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet keeps a delegate that follows the hint here when no other machine has room, and the task says so", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 1; laptopCpu = 0.1;
    yield* Effect.addFinalizer(() => Effect.sync(() => { peerCpu = 0.1; laptopCpu = 1; }));
    const { a } = yield* laptopWith(yield* peers(["east"]));
    expect(yield* hintOf(a)).toBeDefined();
    const key = crypto.randomUUID();
    const reply = yield* a.call("delegate_task", { task: "Review this code. Change nothing.", role: "review", anotherMachine: true, clientRequestId: key });
    expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
    const kept = reply.structuredContent as { childThreadId: string | null; remoteChild?: object };
    expect(kept.childThreadId).not.toBeNull();
    expect(kept.remoteChild).toBeUndefined();
    const decided = (yield* stateOf(key)).body;
    expect(decided).toMatchObject({ state: "ran_locally", environment: "environment-laptop" });
    expect(decided.evidence.decision.verdicts["environment-laptop"]).toBe("missing");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet gives a parent no hint when its link is below full access: T3 refuses it the list", () =>
  Effect.scoped(Effect.gen(function* () {
    yield* Effect.addFinalizer(() => Effect.sync(() => { parentStamp = {}; }));
    parentStamp = { linkOrigin: { ...fullAccess, access: "auto" } };
    const { a } = yield* laptopWith(yield* peers(["east"]));
    const reply = yield* a.call("t3_environment_links", {});
    expect(reply.isError).toBe(true);
    expect(JSON.stringify(reply.content)).toContain("capability_denied");
    expect(JSON.stringify(reply.content)).not.toContain("Fleet can choose");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

// Both machines have one free place, and a tie goes to the first name, "laptop". So only the flag changes the winner.
for (const anotherMachine of [true, false])
  it.live(`Fleet ${anotherMachine ? "places the child on west" : "keeps the child here"} when the hint's anotherMachine is ${anotherMachine} and this machine would win`, () =>
    Effect.scoped(Effect.gen(function* () {
      peerCpu = 0.7; laptopCpu = 0.1;
      yield* Effect.addFinalizer(() => Effect.sync(() => { peerCpu = 0.1; laptopCpu = 1; }));
      const list = yield* peers(["west"]);
      const { a, launches } = yield* laptopWith(list);
      const key = crypto.randomUUID();
      const reply = yield* a.call("delegate_task", { task: "Review this code.", role: "review", anotherMachine, clientRequestId: key });
      expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
      const { taskId, childThreadId } = reply.structuredContent as { taskId: NodeId; childThreadId: string | null };
      const { verdicts } = (yield* stateOf(key)).body.evidence.decision;
      expect(verdicts["environment-west"]).toEqual({ free: 1 });
      expect(verdicts["environment-laptop"]).toEqual(anotherMachine ? "missing" : { free: 1 });
      if (!anotherMachine) {
        expect(childThreadId).not.toBeNull();
        return;
      }
      yield* Queue.take(launches).pipe(Effect.timeout("5 seconds"));
      const west = list[0]!.thread;
      yield* Ref.set(west.reply, "Confirmed terminal result");
      yield* Ref.set(west.status, "completed");
      yield* Deferred.succeed(west.finished, undefined);
      expect(yield* taskResult(a, taskId)).toMatchObject({ status: "completed" });
      expect((yield* taskOf(a, taskId)).remoteChild?.environmentId).toBe("environment-west");
      expect((yield* settleTo(key, ["finished"])).body.state).toBe("finished");
    }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
  );

/** Whether the stalled lookup was told to stop. Its cleanup then takes 5 more seconds, as a stuck Git process can. */
let lookupStopped = false;
const stalled = Effect.never.pipe(
  Effect.onInterrupt(() => Effect.sync(() => { lookupStopped = true; }).pipe(Effect.andThen(Effect.sleep("5 seconds")))),
);
for (const [why, hook, stops] of [
  ["stalls", stalled, true],
  ["crashes", Effect.die(new Error("the lookup crashed")), false],
] as const)
  it.live(`Fleet leaves the hint out and still lists the machines when the repository lookup ${why}`, () =>
    Effect.scoped(Effect.gen(function* () {
      const { a } = yield* laptopWith(yield* peers(["east"]));
      yield* Effect.addFinalizer(() => Effect.sync(() => { identityHook = Effect.void; }));
      identityHook = hook; lookupStopped = false;
      const [reply, ms] = yield* timed(a.call("t3_environment_links", {}));
      expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
      expect(reply.structuredContent).toMatchObject({ links: [{ environmentId: "environment-east" }] });
      expect(reply.structuredContent).not.toHaveProperty("placement");
      expect(ms).toBeLessThan(3500);
      expect(lookupStopped, "the abandoned lookup was left running").toBe(stops);
    }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
  );

for (const [why, stamp, projects] of [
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
