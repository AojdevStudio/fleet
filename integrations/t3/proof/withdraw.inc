
// Pause the real grant in transit, cancel, and reject just the first withdrawal.
it.live("Fleet retries an unused permit after cancellation and a transient refusal", () =>
  Effect.scoped(Effect.gen(function* () {
    const peer = yield* makeBoxThread;
    const east = yield* servePeer(descriptorOf("environment-east","east",{runScopedThreadWait:true}),
      boxToolkitLayer(peer,"environment-east"));
    const offers = yield* SubscriptionRef.make<ReadonlyArray<ProviderContinuationRequests.ProviderContinuationRequest>>([]);
    const db = yield* SqlitePersistence.layerMemory.pipe(Layer.build);
    const a = yield* makeLaptop(db,offers);
    yield* linkTo(a.links,east,"full-access");
    yield* seedParent(a);
    const granted = Promise.withResolvers<void>();
    const cancelled = Promise.withResolvers<void>();
    const returned = Promise.withResolvers<void>();
    let attempts = 0;
    const send: typeof fetch = async (url,init) => {
      if (String(url) !== process.env.T3_FLEET_SERVER+"/v1/threads") return fetch(url,init);
      const body = await new Response(init?.body).text();
      const withdrawal = body.includes('"not_started"');
      if (withdrawal && ++attempts === 1) return new Response(null,{status:503});
      const reply = await fetch(url,init);
      if (withdrawal && reply.ok) returned.resolve();
      if (body.includes('"reserve"') && (await reply.clone().text()).includes('"launch"')) {
        granted.resolve();
        await cancelled.promise;
      }
      return reply;
    };
    const taskId = yield* submit(a,crypto.randomUUID()).pipe(Effect.provideService(FetchHttpClient.Fetch,send));
    yield* Effect.promise(()=>granted.promise).pipe(Effect.timeout("3 seconds"));
    expect((yield* a.call("task_cancel",{taskId})).structuredContent).toMatchObject({status:"cancelled"});
    cancelled.resolve();
    yield* Effect.promise(()=>returned.promise).pipe(Effect.timeout("6 seconds"));
    expect(attempts).toBe(2);
    expect(yield* Ref.get(peer.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 12000,
);
