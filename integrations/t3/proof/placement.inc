
// Exercise the public tool. The peers simulate hardware, projects, provider and child execution.
type Laptop = Effect.Success<ReturnType<typeof makeLaptop>>;
const delegate = (env: Laptop, key: string, role?: "research") =>
  env.call("delegate_task", { task: "Read the repository and summarize it.", ...(role ? { role } : {}), clientRequestId: key }).pipe(
    Effect.map(reply => {
      expect(reply.isError, JSON.stringify(reply.content)).toBe(false);
      return (reply.structuredContent as {taskId: NodeId}).taskId;
    }),
  );
const submit = (env: Laptop, key: string) => delegate(env, key, "research");
const timed = <A, E, R>(effect: Effect.Effect<A, E, R>) => Effect.gen(function* () {
  const start = performance.now();
  const value = yield* effect;
  return [value, performance.now() - start] as const;
});
const taskOf = (env: Laptop, id: NodeId) =>
  env.orchestrator.getThreadProjection(parentThreadId).pipe(Effect.map(p => p.subagents.find(t => t.id === id)!));
const server = process.env.T3_FLEET_SERVER + "/v1/threads";
// The test's own requests go around the log of what T3 sends, with the broker's own token.
const brokerToken = readFileSync(process.env.T3_FLEET_TOKEN_FILE!, "utf8").trim();
const broker = (body: object) => Effect.promise(() => realFetch(server, {
  method: "POST",
  headers: { authorization: "Bearer " + brokerToken, "content-type": "application/json" },
  body: JSON.stringify(body),
}).then(async r => {
  // A refusal can carry a plain text body.
  const text = await r.text();
  const body = text.startsWith("{") ? JSON.parse(text) as Record<string, any> : { error: text };
  return { status: r.status, body };
}));
/** The broker key T3 derives for this parent's request ID. */
const placementKey = (clientRequestId: string) => createHash("sha256")
  .update(JSON.stringify([laptop.environmentId, parentThreadId, parentScope.requestNamespace, clientRequestId])).digest("hex");
const stateOf = (clientRequestId: string) => broker({ op: "status", key: placementKey(clientRequestId) });
/** What T3 has sent the broker for this request ID, in order. */
const sentFor = (clientRequestId: string) =>
  brokerRequests.filter(r => r.key === placementKey(clientRequestId)).map(r => r.op);
/** A decision to stay here makes no later request to the broker, also after a retry's back-off. */
const expectQuiet = (clientRequestId: string, expected: ReadonlyArray<string>) =>
  Effect.sleep("2500 millis").pipe(Effect.andThen(Effect.sync(() =>
    expect(sentFor(clientRequestId), "a request followed a decision to stay here").toEqual(expected))));
/** Request IDs that stayed here in the running case, not yet checked. */
const stayed = new Set<string>();
/**
 * A delegate that took T3's ordinary local path: a child here and no Fleet state at all. The
 * first one in a scope also adds a finalizer that runs before the case's laptop stops: after a
 * retry's back-off, every request ID that stayed here must have nothing but reserves sent for it.
 */
const expectOrdinary = (env: Laptop, id: NodeId, clientRequestId: string) => Effect.gen(function* () {
  if (stayed.size === 0)
    yield* Effect.addFinalizer(() => Effect.sleep("2500 millis").pipe(Effect.andThen(Effect.sync(() => {
      const ids = [...stayed];
      stayed.clear();
      for (const requestId of ids)
        expect(sentFor(requestId).filter(op => op !== "reserve"), "a request followed a decision to stay here").toEqual([]);
    }))));
  stayed.add(clientRequestId);
  const task = yield* taskOf(env, id);
  expect(task.fleet, "Fleet state on a task that stayed here").toBeUndefined();
  expect(task.remoteChild).toBeUndefined();
  expect(task.childThreadId, "no child started here").not.toBeNull();
  return task;
});
/** The operator's step for a slot held with no child: return it by hand. */
const returnByHand = (clientRequestId: string, environment: string) =>
  broker({ op: "not_started", key: placementKey(clientRequestId), environment }).pipe(
    Effect.tap(r => Effect.sync(() => expect(r.body.state).toBe("withdrawn"))));
const settleTo = (clientRequestId: string, states: ReadonlyArray<string>) => stateOf(clientRequestId).pipe(
  Effect.repeat({ until: r => states.includes(r.body.state), schedule: Schedule.spaced("50 millis") }),
  Effect.timeout("6 seconds"));
const peers = (names: ReadonlyArray<string>) => Effect.forEach(names, name => Effect.gen(function* () {
  const thread = yield* makeBoxThread;
  const id = "environment-" + name;
  const ctx = yield* Layer.build(Layer.fresh(NodeHttpServer.layerTest));
  const peer = yield* servePeer(descriptorOf(id, name, {runScopedThreadWait:true}), boxToolkitLayer(thread, id)).pipe(Effect.provide(ctx));
  return { name, thread, peer };
}));
const newLaptop = (home?: string) => Effect.gen(function* () {
  const offers = yield* SubscriptionRef.make<ReadonlyArray<ProviderContinuationRequests.ProviderContinuationRequest>>([]);
  const db = yield* SqlitePersistence.layerMemory.pipe(Layer.build);
  const linking = yield* layerLinkingEnvironment(laptop).pipe(Layer.build);
  return { offers, db, linking, home };
});
const linkAll = (a: Laptop, list: ReadonlyArray<{ peer: Parameters<typeof linkTo>[1] }>) =>
  Effect.forEach(list, p => linkTo(a.links, p.peer, "full-access"), { discard: true });

it.live("Fleet starts a delegate here at once when no peer has the parent's commit, as an ordinary delegate", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 0.1;
    const list = yield* peers(["east", "west"]);
    // The laptop moves one commit ahead of both peers.
    yield* Effect.acquireRelease(
      Effect.sync(() => execFileSync("git", ["commit", "-q", "--allow-empty", "-m", "ahead"], { cwd: process.env.FLEET_FIXTURE! })),
      () => Effect.sync(() => execFileSync("git", ["reset", "-q", "--hard", "HEAD~1"], { cwd: process.env.FLEET_FIXTURE! })));
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const [control, ordinaryMs] = yield* timed(delegate(a, crypto.randomUUID()));
    const key = crypto.randomUUID();
    const [stayed, stayMs] = yield* timed(submit(a, key));
    console.info("No peer has the commit: delegate_task (ms)", stayMs, "ordinary delegate_task (ms)", ordinaryMs);
    yield* expectOrdinary(a, stayed, key);
    yield* expectQuiet(key, ["reserve"]);
    expect(yield* submit(a, key)).toBe(stayed);
    // Cancel, parent Stop and restart behave as they do for the ordinary control.
    const cancelled = yield* Effect.forEach([control, stayed], taskId =>
      a.call("task_cancel", { taskId }).pipe(Effect.map(r => (r.structuredContent as { status: string }).status)));
    expect(cancelled[1]).toBe(cancelled[0]);
    const [control2, stayed2] = [yield* delegate(a, crypto.randomUUID()), yield* submit(a, crypto.randomUUID())];
    yield* a.threads.stopDelegatedTasks({threadId:parentThreadId,commandId:CommandId.make("command:stop:fleet-parent")});
    const stopped = yield* Effect.forEach([control2, stayed2], id => taskResult(a, id));
    expect(stopped[1]?.status).toBe(stopped[0]?.status);
    const restarted = yield* makeLaptop(db, offers, linking);
    yield* restarted.remote.start();
    for (const [c, s] of [[control, stayed], [control2, stayed2]] as const)
      expect((yield* taskOf(restarted, s)).status).toBe((yield* taskOf(restarted, c)).status);
    expect(yield* restarted.projections.getOpenRemoteDelegatedTasks).toEqual([]);
    for (const { thread } of list) expect(yield* Ref.get(thread.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet starts a delegate here when this machine is idle and the peers are full, and records ran_locally", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 1; laptopCpu = 0.1;
    const list = yield* peers(["east", "west"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const key = crypto.randomUUID();
    const [stayed, stayMs] = yield* timed(submit(a, key));
    const [, ordinaryMs] = yield* timed(delegate(a, crypto.randomUUID()));
    console.info("Stay here, ran_locally: delegate_task (ms)", stayMs, "ordinary delegate_task (ms)", ordinaryMs);
    yield* expectOrdinary(a, stayed, key);
    const status = (yield* stateOf(key)).body;
    expect(status).toMatchObject({ state: "ran_locally", environment: laptop.environmentId });
    const verdicts = status.evidence.decision.verdicts;
    expect(Object.keys(verdicts).sort()).toEqual(["environment-east", "environment-laptop", "environment-west"]);
    expect(verdicts["environment-east"]).toBe("cpu");
    expect(verdicts["environment-west"]).toBe("cpu");
    expect(verdicts["environment-laptop"]).toHaveProperty("free");
    yield* expectQuiet(key, ["reserve"]);
    for (const { thread } of list) expect(yield* Ref.get(thread.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet starts a delegate here within the budget when the broker is down or slow", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const down: typeof fetch = async (url, init) =>
      String(url) === server ? Promise.reject(new TypeError("fetch failed")) : fetch(url, init);
    const downKey = crypto.randomUUID();
    const [first, downMs] = yield* timed(submit(a, downKey).pipe(Effect.provideService(FetchHttpClient.Fetch, down)));
    yield* expectOrdinary(a, first, downKey);
    expect(downMs).toBeLessThan(2000);
    // The broker grants east, then its answer arrives after the budget has run out.
    let delayed = false;
    const slow: typeof fetch = async (url, init) => {
      if (String(url) !== server) return fetch(url, init);
      const reserve = !delayed && (await new Response(init?.body).text()).includes('"reserve"');
      delayed ||= reserve;
      const reply = await fetch(url, init);
      if (reserve) await new Promise(resolve => setTimeout(resolve, 6000));
      return reply;
    };
    const key = crypto.randomUUID();
    const [second, slowMs] = yield* timed(submit(a, key).pipe(Effect.provideService(FetchHttpClient.Fetch, slow)));
    console.info("Broker down: delegate_task (ms)", downMs, "broker slower than the budget (ms)", slowMs);
    yield* expectOrdinary(a, second, key);
    expect(slowMs).toBeLessThan(5600);
    // The grant nobody launched stays held, and nothing more is sent for it.
    yield* expectQuiet(downKey, []);
    yield* expectQuiet(key, ["reserve"]);
    expect((yield* stateOf(key)).body).toMatchObject({ state: "held", environment: "environment-east" });
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
    yield* returnByHand(key, "environment-east");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet sends nothing for a lost grant, also after a restart", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking, home } = yield* newLaptop(mkdtempSync(join(tmpdir(), "fleet-laptop-")));
    const key = crypto.randomUUID();
    let away = false;
    // The broker commits the grant and the reply is lost.
    const lost: typeof fetch = async (url, init) => {
      if (String(url) !== server) return fetch(url, init);
      const reserve = (await new Response(init?.body).text()).includes('"reserve"');
      const reply = await fetch(url, init);
      if (reserve && !away) {
        away = true;
        throw new TypeError("fetch failed");
      }
      return reply;
    };
    const stayed = yield* Effect.scoped(Effect.gen(function* () {
      const a = yield* makeLaptop(db, offers, linking, Effect.void, home);
      yield* linkAll(a, list);
      yield* seedParent(a);
      const id = yield* submit(a, key).pipe(Effect.provideService(FetchHttpClient.Fetch, lost));
      yield* expectOrdinary(a, id, key);
      expect(away).toBe(true);
      return id;
    }));
    const before = (yield* stateOf(key)).body;
    expect(before).toMatchObject({ state: "held", environment: "environment-east" });
    const restarted = yield* makeLaptop(db, offers, linking, Effect.void, home);
    yield* restarted.remote.start();
    yield* expectQuiet(key, ["reserve"]);
    console.info("Fleet proof: requests for a lost grant across a restart:", JSON.stringify(sentFor(key)));
    expect((yield* stateOf(key)).body.evidence, "the hold changed").toEqual(before.evidence);
    yield* expectOrdinary(restarted, stayed, key);
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
    yield* returnByHand(key, "environment-east");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

const finishPeer = (thread: BoxThread) => Effect.gen(function* () {
  yield* Ref.set(thread.reply, "Confirmed terminal result");
  yield* Ref.set(thread.status, "completed");
  yield* Deferred.succeed(thread.finished, undefined);
});

it.live("Fleet starts nothing and returns nothing when a retry cannot read the first task", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const launches = yield* Queue.unbounded<string>();
    yield* Ref.set(list[0]!.thread.afterLaunch, Queue.offer(launches, "east").pipe(Effect.asVoid));
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const key = crypto.randomUUID();
    const placed = yield* submit(a, key);
    expect(yield* Queue.take(launches)).toEqual("east");
    // Fail every read of the first task for the length of the retry, the follower's included.
    failFleetTaskReads = true;
    fleetTaskReadFailures = 0;
    const retry = yield* a.call("delegate_task", { task: "Read the repository and summarize it.", role: "research", clientRequestId: key })
      .pipe(Effect.ensuring(Effect.sync(() => { failFleetTaskReads = false; })));
    const fired = fleetTaskReadFailures > 0;
    console.info("Fleet proof: retry with a failed task read:", fired, JSON.stringify(retry.content).slice(0, 160));
    expect(fired, "the injected read failure never fired").toBe(true);
    expect(retry.isError, "a failed read was taken as no task").toBe(true);
    const tasks = (yield* a.orchestrator.getThreadProjection(parentThreadId)).subagents;
    expect(tasks.filter(t => t.childThreadId !== null), "a second child started here").toHaveLength(0);
    expect(tasks).toHaveLength(1);
    expect((yield* stateOf(key)).body.state, "the live peer's slot was returned").toBe("held");
    // Once the read works, a retry returns the first task.
    expect(yield* submit(a, key)).toBe(placed);
    yield* finishPeer(list[0]!.thread);
    expect(yield* taskResult(a, placed)).toMatchObject({ status: "completed" });
    expect((yield* settleTo(key, ["finished"])).body.state).toBe("finished");
    expect(yield* Queue.size(launches)).toBe(0);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

const slowAcceptMs = Number(process.env.FLEET_SLOW_ACCEPT_MS ?? 2000);
it.live("Fleet keeps one task when a retry arrives while a slow local accept is in flight", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const started = Promise.withResolvers<void>();
    Object.assign(slowAccept, { remaining: 1, ms: slowAcceptMs, started: () => started.resolve() });
    let down = true;
    const outage: typeof fetch = async (url, init) =>
      String(url) === server && down ? Promise.reject(new TypeError("fetch failed")) : fetch(url, init);
    const key = crypto.randomUUID();
    // The broker is away, so the first call stays here. Its local accept is slow.
    const first = yield* submit(a, key).pipe(Effect.provideService(FetchHttpClient.Fetch, outage), Effect.forkChild);
    yield* Effect.promise(() => started.promise);
    down = false;
    yield* Effect.sleep(Math.max(0, slowAcceptMs - 500));
    const retried = yield* submit(a, key);
    const firstId = yield* Fiber.join(first);
    expect(retried).toBe(firstId);
    const tasks = (yield* a.orchestrator.getThreadProjection(parentThreadId)).subagents;
    expect(tasks, "the retry made a second task").toHaveLength(1);
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), slowAcceptMs + 20000,
);

const budgetCase = (name: string, links: number, step: (a: Laptop) => Effect.Effect<number, unknown, Scope.Scope>) =>
  it.live(name, () =>
    Effect.scoped(Effect.gen(function* () {
      peerCpu = 0.1; laptopCpu = 0.1;
      const list = yield* peers(["p1", "p2", "p3", "p4", "p5"].slice(0, links));
      const { offers, db, linking } = yield* newLaptop();
      const a = yield* makeLaptop(db, offers, linking);
      yield* linkAll(a, list);
      yield* seedParent(a);
      const ms = yield* step(a);
      console.info(name, "(ms)", ms);
      expect(ms).toBeLessThan(5600);
    }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
  );
const timedHere = (a: Laptop) => Effect.suspend(() => {
  const key = crypto.randomUUID();
  return timed(submit(a, key)).pipe(Effect.tap(([id]) => expectOrdinary(a, id, key)), Effect.map(([, ms]) => ms));
});

budgetCase("Fleet stays inside the budget with five slow links", 5, a =>
  Effect.sync(() => { peerDelayMs = 8000; }).pipe(Effect.andThen(timedHere(a)),
    Effect.ensuring(Effect.sync(() => { peerDelayMs = 0; }))));

budgetCase("Fleet stays here when the link read fails", 1, a =>
  Effect.sync(() => { failLinks = 1; }).pipe(Effect.andThen(timedHere(a)),
    Effect.ensuring(Effect.sync(() => { failLinks = 0; }))));

budgetCase("Fleet stays inside the budget when the token file never answers", 1, a => Effect.gen(function* () {
  // Swap the token file for a named pipe with no writer: reading it blocks.
  const tokenFile = process.env.T3_FLEET_TOKEN_FILE!;
  const saved = tokenFile + ".saved";
  renameSync(tokenFile, saved);
  execFileSync("mkfifo", [tokenFile]);
  return yield* timedHere(a).pipe(Effect.ensuring(Effect.sync(() => {
    // Answer a reader still blocked on the pipe. ENXIO means none is left.
    try {
      const fd = openSync(tokenFile, constants.O_WRONLY | constants.O_NONBLOCK);
      writeSync(fd, readFileSync(saved));
      closeSync(fd);
    } catch (error) {
      expect((error as NodeJS.ErrnoException).code).toBe("ENXIO");
    }
    rmSync(tokenFile);
    renameSync(saved, tokenFile);
  })));
}));
it.live("Fleet keeps a delegate here when its own read fails, and still picks a peer whose read worked", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east", "west"]);
    const launches = yield* Queue.unbounded<string>();
    for (const { name, thread } of list) yield* Ref.set(thread.afterLaunch, Queue.offer(launches, name).pipe(Effect.asVoid));
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    let reserves = 0;
    const counted: typeof fetch = async (url, init) => {
      if (String(url) === server && (await new Response(init?.body).text()).includes('"op":"reserve"')) reserves++;
      return fetch(url, init);
    };
    failLaptopReads = 1;
    const stayedKey = crypto.randomUUID();
    const stayed = yield* submit(a, stayedKey).pipe(Effect.provideService(FetchHttpClient.Fetch, counted));
    failLaptopReads = 0;
    console.info("Fleet proof: reserves sent after a failed local read:", reserves);
    expect(reserves, "a reserve was sent without this machine's reading").toBe(0);
    yield* expectOrdinary(a, stayed, stayedKey);
    // A peer whose read fails is only not a candidate. West fails, east is chosen.
    failPeerRead = "environment-west";
    const key = crypto.randomUUID();
    const placed = yield* submit(a, key).pipe(Effect.ensuring(Effect.sync(() => { failPeerRead = undefined; })));
    expect(yield* Queue.take(launches)).toEqual("east");
    expect((yield* stateOf(key)).body.evidence.decision.verdicts["environment-west"]).toBe("missing");
    yield* finishPeer(list[0]!.thread);
    expect(yield* taskResult(a, placed)).toMatchObject({ status: "completed" });
    expect((yield* settleTo(key, ["finished"])).body.state).toBe("finished");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

/** A fetch that loses the reply to the first reserve after the broker committed it. */
const losingFirstReply = () => {
  let lost = false;
  const send: typeof fetch = async (url, init) => {
    if (String(url) !== server) return fetch(url, init);
    const reserve = (await new Response(init?.body).text()).includes('"op":"reserve"');
    const reply = await fetch(url, init);
    if (reserve && !lost) {
      lost = true;
      throw new TypeError("fetch failed");
    }
    return reply;
  };
  return send;
};

it.live("Fleet stays here when the broker refuses, and sends nothing more", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    // An unknown field, which is how a broker older than `local` refuses every reserve.
    const unknown: typeof fetch = async (url, init) => {
      if (String(url) !== server) return fetch(url, init);
      const body = await new Response(init?.body).text();
      return fetch(url, body.includes('"op":"reserve"') ? { ...init, body: body.replace('{"op":"reserve"', '{"op":"reserve","unknown":1') } : init);
    };
    const first = crypto.randomUUID();
    yield* expectOrdinary(a, yield* submit(a, first).pipe(Effect.provideService(FetchHttpClient.Fetch, unknown)), first);
    // A key Fleet already knows for another project.
    const second = crypto.randomUUID();
    yield* broker({ op: "reserve", key: placementKey(second), project: "example.org/other", model: "codex/gpt-5.4", samples: {} });
    yield* expectOrdinary(a, yield* submit(a, second), second);
    yield* expectQuiet(first, ["reserve"]);
    yield* expectQuiet(second, ["reserve"]);
    expect((yield* stateOf(first)).status, "Fleet recorded the refused request").toBe(400);
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet sends nothing more for a lost grant after the token changes", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const key = crypto.randomUUID();
    const tokenFile = process.env.T3_FLEET_TOKEN_FILE!;
    const stayed = yield* submit(a, key).pipe(Effect.provideService(FetchHttpClient.Fetch, losingFirstReply()));
    yield* expectOrdinary(a, stayed, key);
    const before = (yield* stateOf(key)).body;
    expect(before).toMatchObject({ state: "held", environment: "environment-east" });
    // The token rotates, so any further request from T3 would be refused before Fleet reads the key.
    yield* Effect.acquireRelease(
      Effect.sync(() => writeFileSync(tokenFile, "rotated-" + brokerToken)),
      () => Effect.sync(() => writeFileSync(tokenFile, brokerToken)));
    yield* expectQuiet(key, ["reserve"]);
    console.info("Fleet proof: requests for a lost grant after a token change:", JSON.stringify(sentFor(key)));
    expect((yield* stateOf(key)).body.evidence, "the hold changed").toEqual(before.evidence);
    yield* returnByHand(key, "environment-east");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet runs a retry with another model here after a lost grant, and leaves the hold alone", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const key = crypto.randomUUID();
    // The grant's reply is lost and the local start fails, so no task holds the request.
    failAccepts = 1;
    const first = yield* a.call("delegate_task", { task: "Read the repository and summarize it.", role: "research", clientRequestId: key })
      .pipe(Effect.provideService(FetchHttpClient.Fetch, losingFirstReply()));
    expect(first.isError).toBe(true);
    const before = (yield* stateOf(key)).body;
    expect(before).toMatchObject({ state: "held", environment: "environment-east" });
    const retry = yield* a.call("delegate_task", { task: "Read the repository and summarize it.", role: "research", clientRequestId: key,
      target: { providerInstanceId: instanceId, model: "gpt-5.5" } });
    expect(retry.isError, JSON.stringify(retry.content)).toBe(false);
    const child = yield* expectOrdinary(a, (retry.structuredContent as { taskId: NodeId }).taskId, key);
    expect(child.modelSelection?.model).toBe("gpt-5.5");
    yield* expectQuiet(key, ["reserve", "reserve"]);
    console.info("Fleet proof: requests for a retry with another model:", JSON.stringify(sentFor(key)));
    expect((yield* stateOf(key)).body.evidence, "the first hold changed").toEqual(before.evidence);
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
    yield* returnByHand(key, "environment-east");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

/**
 * While set, every write of a link's outcome, which T3 makes after each answered peer call, runs on
 * for 8 seconds and cannot be interrupted, as a write T3's SQLite worker has posted runs to the end.
 */
let stallLinkWrites = false;
/** The laptop's links, as PeerLinks.testkit builds them, with the link store's outcome write stallable. */
const stallableLinking = () => PeerMcpClient.layer.pipe(
  Layer.provideMerge(Layer.effect(PeerLinks.PeerLinks, Effect.map(PeerLinks.PeerLinks, real => PeerLinks.PeerLinks.of({ ...real,
    recordOutcome: (environmentId, outcome) => Effect.suspend(() => stallLinkWrites
      ? Effect.uninterruptible(Effect.sleep("8 seconds")).pipe(Effect.andThen(real.recordOutcome(environmentId, outcome)))
      : real.recordOutcome(environmentId, outcome)),
  }))).pipe(Layer.provideMerge(PeerLinks.layer))),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(SqlitePersistence.layerMemory),
  Layer.provideMerge(ServerSecretStore.layer),
  Layer.provide(FetchHttpClient.layer),
  Layer.provide(Layer.succeed(PeerLinks.LoopbackHost, (host) => host === "localhost")),
  Layer.provideMerge(Layer.succeed(ServerEnvironment.ServerEnvironment, {
    getEnvironmentId: Effect.succeed(laptop.environmentId),
    getDescriptor: Effect.succeed(laptop),
  })),
  Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "t3-peer-link-here-" })),
  Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
  Layer.fresh,
);

it.live("Fleet starts a delegate here within the deadline while the link store's write stalls", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const offers = yield* SubscriptionRef.make<ReadonlyArray<ProviderContinuationRequests.ProviderContinuationRequest>>([]);
    const db = yield* SqlitePersistence.layerMemory.pipe(Layer.build);
    const a = yield* makeLaptop(db, offers, yield* stallableLinking().pipe(Layer.build));
    yield* linkAll(a, list);
    yield* seedParent(a);
    yield* Effect.addFinalizer(() => Effect.sync(() => { stallLinkWrites = false; }));
    // Each answered peer call, the links read and every sample, is followed by a write that stalls.
    stallLinkWrites = true;
    const stalledKey = crypto.randomUUID();
    const [one, stalledMs] = yield* timed(submit(a, stalledKey));
    stallLinkWrites = false;
    yield* expectOrdinary(a, one, stalledKey);
    // ran_locally that arrives at the edge of the deadline.
    peerCpu = 1; laptopCpu = 0.1;
    const edge: typeof fetch = async (url, init) => {
      const reply = await fetch(url, init);
      if (String(url) === server) await new Promise(resolve => setTimeout(resolve, 4800));
      return reply;
    };
    const edgeKey = crypto.randomUUID();
    const [two, edgeMs] = yield* timed(submit(a, edgeKey).pipe(Effect.provideService(FetchHttpClient.Fetch, edge)));
    yield* expectOrdinary(a, two, edgeKey);
    console.info("Stalled link store write (ms)", stalledMs, "edge reply (ms)", edgeMs);
    for (const ms of [stalledMs, edgeMs]) expect(ms).toBeLessThan(5600);
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 40000,
);

/** The wall clock as T3 reads it, stepped back by `back` milliseconds. Sleeps and the monotonic clock stay real. */
const steppedClock = (real: Clock.Clock, step: { back: number }): Clock.Clock => ({
  currentTimeMillisUnsafe: () => real.currentTimeMillisUnsafe() - step.back,
  currentTimeMillis: Effect.sync(() => real.currentTimeMillisUnsafe() - step.back),
  currentTimeNanosUnsafe: () => real.currentTimeNanosUnsafe() - BigInt(step.back) * 1_000_000n,
  currentTimeNanos: Effect.sync(() => real.currentTimeNanosUnsafe() - BigInt(step.back) * 1_000_000n),
  monotonicTimeNanosUnsafe: () => real.monotonicTimeNanosUnsafe(),
  monotonicTimeNanos: real.monotonicTimeNanos,
  sleep: duration => real.sleep(duration),
});

it.live("Fleet keeps the deadline in real time when the wall clock steps back during the decision", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    // The wall clock steps back 3 seconds while east is sampled, and the grant arrives 6 real seconds later.
    const step = { back: 0 };
    onPeerRead = () => { step.back = 3000; };
    yield* Effect.addFinalizer(() => Effect.sync(() => { onPeerRead = () => {}; }));
    const slow: typeof fetch = async (url, init) => {
      if (String(url) !== server) return fetch(url, init);
      const reserve = (await new Response(init?.body).text()).includes('"op":"reserve"');
      const reply = await fetch(url, init);
      if (reserve) await new Promise(resolve => setTimeout(resolve, 6000));
      return reply;
    };
    const key = crypto.randomUUID();
    const clock = steppedClock(yield* Clock.Clock, step);
    const [id, ms] = yield* timed(submit(a, key).pipe(
      Effect.provideService(FetchHttpClient.Fetch, slow), Effect.provideService(Clock.Clock, clock)));
    console.info("Wall clock stepped back 3 s: delegate_task (ms)", ms);
    expect(step.back, "the clock never stepped").toBe(3000);
    expect(ms).toBeLessThan(5600);
    yield* expectOrdinary(a, id, key);
    expect((yield* stateOf(key)).body).toMatchObject({ state: "held", environment: "environment-east" });
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
    yield* returnByHand(key, "environment-east");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

/** The broker's board, read with the operator's token. */
const board = Effect.promise(() => realFetch(server + "?limit=500", { headers: { authorization: "Bearer " + brokerToken } })
  .then(r => r.json() as Promise<{ holds: Record<string, string>; requests: ReadonlyArray<{ key: string; state: string; environment: string | null }> }>));
/**
 * The README's recovery steps. Read the board, read each of this parent's tasks with task_status,
 * and keep every held key that no unfinished task names as its placementKey. Check each with
 * status, then return it with not_started for the environment it holds. Returns the keys returned.
 */
const returnLostGrants = (env: Laptop) => Effect.gen(function* () {
  const { holds } = yield* board;
  const tasks = (yield* env.orchestrator.getThreadProjection(parentThreadId)).subagents;
  const named = new Set<string>();
  for (const task of tasks) {
    const status = (yield* env.call("task_status", { taskId: task.id })).structuredContent as { placementKey?: string; status: string };
    if (status.placementKey !== undefined && !["completed", "failed", "cancelled", "interrupted"].includes(status.status))
      named.add(status.placementKey);
  }
  const lost = Object.keys(holds).filter(key => !named.has(key));
  for (const key of lost) {
    const status = (yield* broker({ op: "status", key })).body;
    expect(status, "a lost grant that is not held").toMatchObject({ state: "held", environment: holds[key] });
    expect((yield* broker({ op: "not_started", key, environment: holds[key] })).body.state).toBe("withdrawn");
  }
  return lost;
});

it.live("Fleet returns a lost grant's slot by the recovery steps on the board", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const launches = yield* Queue.unbounded<string>();
    yield* Ref.set(list[0]!.thread.afterLaunch, Queue.offer(launches, "east").pipe(Effect.asVoid));
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    // Two lost grants fill east, whose limit is 2, so the next delegate has no peer.
    const lost = [crypto.randomUUID(), crypto.randomUUID()];
    for (const key of lost) {
      const id = yield* submit(a, key).pipe(Effect.provideService(FetchHttpClient.Fetch, losingFirstReply()));
      yield* expectOrdinary(a, id, key);
      // T3 shows no key for a delegate that stayed here, so the board is the only way to find the grant.
      expect((yield* a.call("task_status", { taskId: id })).structuredContent).not.toHaveProperty("placementKey");
    }
    const full = crypto.randomUUID();
    yield* expectOrdinary(a, yield* submit(a, full), full);
    expect((yield* stateOf(full)).body.state, "east still had room").toBe("ran_locally");
    // The first walk finds both: no task here names either key.
    const firstWalk = yield* returnLostGrants(a);
    expect(firstWalk.sort()).toEqual(lost.map(placementKey).sort());
    // The slots are back: a delegate is placed on east.
    const placedKey = crypto.randomUUID();
    const placed = yield* submit(a, placedKey);
    expect(yield* Queue.take(launches)).toEqual("east");
    // A running child accounts for its own hold, so a second walk returns nothing.
    expect(Object.keys((yield* board).holds)).toContain(placementKey(placedKey));
    expect(yield* returnLostGrants(a)).toEqual([]);
    yield* finishPeer(list[0]!.thread);
    expect(yield* taskResult(a, placed)).toMatchObject({ status: "completed" });
    expect((yield* taskOf(a, placed)).remoteChild?.environmentId).toBe("environment-east");
    expect((yield* settleTo(placedKey, ["finished"])).body.state).toBe("finished");
    expect((yield* board).holds).toEqual({});
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet gives a provider the project disables a not-eligible local verdict", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 1; laptopCpu = 0.1;
    const list = yield* peers(["east", "west"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    yield* a.settings.updateSettings({ projectSettingsOverrides: {
      [ProjectId.make("project:laptop")]: { providerInstances: { [instanceId]: { enabled: false } } } } });
    const key = crypto.randomUUID();
    const placed = yield* a.call("delegate_task", { task: "Read the repository and summarize it.", role: "research", clientRequestId: key });
    const control = yield* a.call("delegate_task", { task: "Read the repository and summarize it.", clientRequestId: crypto.randomUUID() });
    // Never worse off: placement refuses the child exactly as the ordinary path does.
    expect(placed.isError).toBe(control.isError);
    const verdicts = (yield* stateOf(key)).body.evidence.decision.verdicts;
    console.info("Fleet proof: Local verdict with the provider disabled:", JSON.stringify(verdicts["environment-laptop"]));
    expect(verdicts["environment-laptop"]).toBe("no_model");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet starts a delegate once on a peer that has more room than this machine", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 0.1;
    const list = yield* peers(["east", "west"]);
    const launches = yield* Queue.unbounded<string>();
    for (const { name, thread } of list) yield* Ref.set(thread.afterLaunch, Queue.offer(launches, name).pipe(Effect.asVoid));
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const key = crypto.randomUUID();
    const [placed, placedMs] = yield* timed(submit(a, key));
    const host = yield* Queue.take(launches);
    console.info("Placed on a peer: delegate_task (ms)", placedMs);
    const status = (yield* stateOf(key)).body;
    expect(status).toMatchObject({ state: "held", environment: "environment-" + host });
    const verdicts = status.evidence.decision.verdicts;
    expect(verdicts["environment-" + host].free).toBeGreaterThan(verdicts["environment-laptop"].free);
    const peer = list.find(p => p.name === host)!.thread;
    yield* Ref.set(peer.reply, "Confirmed terminal result");
    yield* Ref.set(peer.status, "completed");
    yield* Deferred.succeed(peer.finished, undefined);
    expect(yield* taskResult(a, placed)).toMatchObject({ status: "completed" });
    const task = yield* taskOf(a, placed);
    expect(task.childThreadId).toBeNull();
    expect(task.remoteChild?.environmentId).toEqual("environment-" + host);
    expect(yield* Queue.size(launches)).toBe(0);
    expect((yield* settleTo(key, ["finished"])).body.state).toBe("finished");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

/** A task an older patch queued to wait for capacity. It never starts here. */
const queueAsOlderPatch = (env: Laptop) => Effect.gen(function* () {
  const key = createHash("sha256").update(crypto.randomUUID()).digest("hex");
  const { thread } = yield* env.orchestrator.getThreadProjection(parentThreadId);
  const revision = execFileSync("git", ["rev-parse", "HEAD"], { cwd: process.env.FLEET_FIXTURE!, encoding: "utf8" }).trim();
  const record = yield* env.threads.dispatch({
    type: "delegated_task.remote.request",
    commandId: CommandId.make("command:fleet:" + key),
    parentThreadId, parentRunId, parentNodeId: parentRootNode,
    task: "Read the repository and summarize it.",
    driver: ProviderDriverKind.make("remote"),
    modelSelection,
    fleet: { key, project: "github.com/acme/app", revision, runtimeMode: thread.runtimeMode,
      interactionMode: thread.interactionMode, caller: instanceId },
    queued: true,
    completionWake: "always",
  });
  const updated = record.storedEvents.find(e => e.event.type === "subagent.updated")!.event;
  return (updated as { payload: { id: NodeId } }).payload.id;
});

it.live("Fleet spreads a burst, starts the overflow here, and resumes an older queued task after a restart", () =>
  Effect.scoped(Effect.gen(function* () {
    // Each peer has room for one more thread and this machine has none.
    peerCpu = 0.75; laptopCpu = 1;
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
      const requestIds = new Map<NodeId, string>();
      const ids = yield* Effect.forEach([1,2,3], () => Effect.suspend(() => {
        const requestId = crypto.randomUUID();
        return submit(a, requestId).pipe(Effect.tap(id => Effect.sync(() => requestIds.set(id, requestId))));
      }), {concurrency:"unbounded"});
      console.info("Three acknowledgements (ms)",performance.now()-start);
      const hosts = [yield* Queue.take(launches), yield* Queue.take(launches)];
      console.info("Two remote launches (ms)", performance.now()-start,"peer samples", machineReads);
      expect(hosts.sort()).toEqual(["east","west"]);
      const settled = yield* a.orchestrator.streamStoredEventsFrom({threadId:parentThreadId,afterSequence:0,eventType:"subagent.updated"}).pipe(
        Stream.filter(s=>s.event.type==="subagent.updated" && s.event.payload.remoteChild!==undefined),
        Stream.take(2),Stream.runCollect);
      expect(settled.length).toBe(2);
      expect(failReply).toBe(false);
      const tasks = (yield* a.orchestrator.getThreadProjection(parentThreadId)).subagents;
      expect(tasks).toHaveLength(3);
      expect(tasks.filter(t=>t.remoteChild).map(t=>t.remoteChild?.runId)).toEqual([boxRunId,boxRunId]);
      const overflow = tasks.filter(t=>!t.remoteChild);
      expect(overflow).toHaveLength(1);
      yield* expectOrdinary(a, overflow[0]!.id, requestIds.get(overflow[0]!.id)!);
      expect(yield* Queue.size(launches)).toBe(0);
      const free = tasks.find(t=>t.remoteChild?.environmentId==="environment-east")!.id;
      const older = yield* queueAsOlderPatch(a);
      if (process.env.FLEET_CANCEL) {
        expect((yield* a.call("task_cancel",{taskId:free})).structuredContent).toMatchObject({status:"cancel_requested"});
        expect((yield* a.call("task_cancel",{taskId:free})).structuredContent).toMatchObject({status:"cancelled"});
        // Restart before the peer confirms a terminal run. The slot still needs a release.
        expect((yield* a.projections.getOpenRemoteDelegatedTasks).map(t=>t.taskId)).toContain(free);
      }
      ids.splice(ids.indexOf(overflow[0]!.id), 1);
      return {ids,free,
        remaining:older};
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
    expect((yield* taskOf(after,remaining)).childThreadId).toBeNull();
    yield* Ref.set(second.status,"completed");
    yield* Deferred.succeed(second.finished,undefined);
    for(const id of ids) expect((yield* taskResult(after,id))?.status).toBe(id===free ? status : "completed");
    expect(yield* Queue.size(launches)).toBe(0);
    expect(yield* after.projections.getOpenRemoteDelegatedTasks).toEqual([]);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);
