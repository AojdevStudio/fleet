
// Hold the follower before it launches a granted task, cancel, and reject just the first return.
it.live("Fleet retries an unused permit after cancellation and a transient refusal", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const peer = yield* makeBoxThread;
    const east = yield* servePeer(descriptorOf("environment-east","east",{runScopedThreadWait:true}),
      boxToolkitLayer(peer,undefined,"environment-east"));
    const offers = yield* SubscriptionRef.make<ReadonlyArray<ProviderContinuationRequests.ProviderContinuationRequest>>([]);
    const db = yield* SqlitePersistence.layerMemory.pipe(Layer.build);
    const gate = yield* Deferred.make<void>();
    const a = yield* makeLaptop(db,offers,undefined,Deferred.await(gate));
    yield* linkTo(a.links,east,"full-access");
    yield* seedParent(a);
    const returned = Promise.withResolvers<void>();
    let attempts = 0;
    const send: typeof fetch = async (url,init) => {
      if (String(url) !== server) return fetch(url,init);
      const body = await new Response(init?.body).text();
      const withdrawal = body.includes('"not_started"');
      if (withdrawal && ++attempts === 1) return new Response(null,{status:503});
      const reply = await fetch(url,init);
      if (withdrawal && reply.ok) returned.resolve();
      return reply;
    };
    const key = crypto.randomUUID();
    const taskId = yield* submit(a,key).pipe(Effect.provideService(FetchHttpClient.Fetch,send));
    expect((yield* taskOf(a,taskId)).fleet).toBeDefined();
    expect((yield* stateOf(key)).body.state).toBe("held");
    expect((yield* a.call("task_cancel",{taskId})).structuredContent).toMatchObject({status:"cancelled"});
    yield* Deferred.succeed(gate,undefined);
    yield* Effect.promise(()=>returned.promise).pipe(Effect.timeout("6 seconds"));
    expect(attempts).toBe(2);
    expect((yield* stateOf(key)).body.state).toBe("withdrawn");
    expect(yield* Ref.get(peer.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 12000,
);
