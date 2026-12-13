
// Exercise the public tool. The peers simulate hardware, projects, provider and child execution.
const submit = (env: Effect.Success<ReturnType<typeof makeLaptop>>, key: string) =>
  env.call("delegate_task", { task: "Read the repository and summarize it.", role: "research", clientRequestId: key }).pipe(
    Effect.map(reply => {
      expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
      expect(reply.structuredContent).toMatchObject({ childThreadId: null, workState: "working" });
      return (reply.structuredContent as {taskId: NodeId}).taskId;
    }),
  );

it.live("Fleet accepts an untargeted task without a peer, deduplicates and cancels", () =>
  Effect.scoped(Effect.gen(function* () {
    const offers = yield* SubscriptionRef.make<ReadonlyArray<ProviderContinuationRequests.ProviderContinuationRequest>>([]);
    const db = yield* SqlitePersistence.layerMemory.pipe(Layer.build);
    const a = yield* makeLaptop(db, offers);
    yield* seedParent(a);
    const key = crypto.randomUUID();
    const first = yield* submit(a, key);
    expect(yield* submit(a, key)).toBe(first);
    const { subagents } = yield* a.orchestrator.getThreadProjection(parentThreadId);
    expect(subagents).toHaveLength(1);
    expect(subagents[0]).toMatchObject({status:"pending", childThreadId:null, result:null});
    expect((yield* a.call("task_cancel",{ taskId:first })).structuredContent).toMatchObject({status:"cancelled"});
    expect((yield* a.call("task_status",{ taskId:first })).structuredContent).toMatchObject({status:"cancelled"});
    const stopped=yield* submit(a,crypto.randomUUID());
    yield* a.threads.stopDelegatedTasks({threadId:parentThreadId,commandId:CommandId.make("command:stop:fleet-parent")});
    expect(yield* taskResult(a,stopped)).toMatchObject({status:"interrupted"});
    expect(yield* a.projections.getOpenRemoteDelegatedTasks).toEqual([]);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))),
);

it.live("Fleet spreads a burst, survives a restart and starts waiting work without a parent retry", () =>
  Effect.scoped(Effect.gen(function* () {
    const first = yield* makeBoxThread;
    machineReads=0;
    failReply=process.env.FLEET_LOST_REPLY==="1";
    const second = yield* makeBoxThread;
    const worker = (id: string, thread: BoxThread) =>
      Layer.build(Layer.fresh(NodeHttpServer.layerTest)).pipe(Effect.flatMap(ctx => servePeer(descriptorOf(id, id, {runScopedThreadWait:true}), boxToolkitLayer(thread,id)).pipe(Effect.provide(ctx))));
    const east = yield* worker("environment-east",first);
    const west = yield* worker("environment-west",second);
    const launches = yield* Queue.unbounded<string>();
    for(const [name, peer] of [["east",first],["west",second]] as const)
      yield* Ref.set(peer.afterLaunch, Queue.offer(launches, name).pipe(Effect.asVoid));
    const offers = yield* SubscriptionRef.make<ReadonlyArray<ProviderContinuationRequests.ProviderContinuationRequest>>([]);
    const db = yield* SqlitePersistence.layerMemory.pipe(Layer.build);
    const linking = yield* layerLinkingEnvironment(laptop).pipe(Layer.build);
    const {ids, free, remaining} = yield* Effect.scoped(Effect.gen(function* () {
      const a = yield* makeLaptop(db,offers,linking);
      yield* linkTo(a.links,east,"full-access");
      yield* linkTo(a.links,west,"full-access");
      yield* seedParent(a);
      const start = performance.now();
      const ids = yield* Effect.forEach([1,2,3], () => submit(a,crypto.randomUUID()), {concurrency:"unbounded"});
      console.info("Three durable acknowledgements (ms)",performance.now()-start);
      const hosts = [yield* Queue.take(launches), yield* Queue.take(launches)];
      console.info("Two remote launches (ms)", performance.now()-start,"peer samples", machineReads);
      expect(machineReads).toBe(2);
      expect(hosts.sort()).toEqual(["east","west"]);
      const settled = yield* a.orchestrator.streamStoredEventsFrom({threadId:parentThreadId,afterSequence:0,eventType:"subagent.updated"}).pipe(
        Stream.filter(s=>s.event.type==="subagent.updated" && s.event.payload.remoteChild!==undefined),
        Stream.take(2),Stream.runCollect);
      expect(settled.length).toBe(2);
      expect(failReply).toBe(false);
      const tasks = (yield* a.orchestrator.getThreadProjection(parentThreadId)).subagents;
      expect(tasks).toHaveLength(3);
      expect(tasks.filter(t=>t.remoteChild).map(t=>t.remoteChild?.runId)).toEqual([boxRunId,boxRunId]);
      expect(tasks.filter(t=>t.status==="pending")).toHaveLength(1);
      expect(yield* Queue.size(launches)).toBe(0);
      const free = tasks.find(t=>t.remoteChild?.environmentId==="environment-east")!.id;
      if (process.env.FLEET_CANCEL) {
        expect((yield* a.call("task_cancel",{taskId:free})).structuredContent).toMatchObject({status:"cancel_requested"});
        expect((yield* a.call("task_cancel",{taskId:free})).structuredContent).toMatchObject({status:"cancelled"});
        // Restart before the peer confirms a terminal run. The slot still needs a release.
        expect((yield* a.projections.getOpenRemoteDelegatedTasks).map(t=>t.taskId)).toContain(free);
      }
      return {ids,free,
        remaining:tasks.find(t=>t.status==="pending")!.id};
    }));
    yield* Ref.set(first.reply,"Confirmed terminal result");
    yield* Ref.set(first.status,"completed");
    yield* Deferred.succeed(first.finished,undefined);
    const after = yield* makeLaptop(db,offers,linking);
    yield* after.remote.start();
    expect(yield* Queue.take(launches)).toBe("east");
    const status = process.env.FLEET_CANCEL ? "cancelled" : "completed";
    expect(yield* taskResult(after,free)).toMatchObject({status});
    expect(yield* taskResult(after,remaining)).toMatchObject({status:"completed"});
    yield* Ref.set(second.status,"completed");
    yield* Deferred.succeed(second.finished,undefined);
    for(const id of ids) expect((yield* taskResult(after,id))?.status).toBe(id===free ? status : "completed");
    expect(yield* Queue.size(launches)).toBe(0);
    expect(yield* after.projections.getOpenRemoteDelegatedTasks).toEqual([]);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);
