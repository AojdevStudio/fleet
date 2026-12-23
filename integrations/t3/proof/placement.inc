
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
// The test's own requests go straight to the broker, around the proxy that logs T3's.
const direct = process.env.FLEET_BROKER_DIRECT + "/v1/threads";
const brokerToken = readFileSync(process.env.T3_FLEET_TOKEN_FILE!, "utf8").trim();
const broker = (body: object) => Effect.promise(() => realFetch(direct, {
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
/** What of T3's reached the broker for this request ID, in order. */
const sentFor = (clientRequestId: string) =>
  brokerRequests().filter(r => r.key === placementKey(clientRequestId)).map(r => r.op);
/** Request IDs whose decisions a case expects to send other than one reserve, and why. */
const expectedReserves = new Map<string, { readonly reserves: number; readonly why: string }>();
/** Says that the calls for this request ID send `reserves` reserves in all, and why. */
const sends = (clientRequestId: string, reserves: number, why: string) =>
  Effect.sync(() => { expectedReserves.set(clientRequestId, { reserves, why }); });
/**
 * Every laptop of the proof. Each research or review call through it is a placement decision.
 * Before the laptop stops, after a retry's back-off, a finalizer checks every request ID this
 * laptop decided, and every key it sent anything for: one that is not a Fleet task here stayed
 * here, and exactly its reserves must have reached the broker, one unless the case said
 * otherwise with `sends`, and nothing else.
 */
const makeLaptop = (...args: Parameters<typeof makeLaptopBase>) => Effect.gen(function* () {
  const base = yield* makeLaptopBase(...args);
  const from = brokerRequests().length;
  const decided = new Set<string>();
  yield* Effect.addFinalizer(() => Effect.gen(function* () {
    // Every laptop waits out a retry's back-off before it stops, also one that decided nothing.
    // A real timer, since a case on the test clock would never wake from Effect.sleep.
    yield* Effect.promise(() => new Promise(resolve => setTimeout(resolve, 2500)));
    const keys = new Set([...decided].map(placementKey));
    const seen = new Set(brokerRequests().slice(from).map(r => r.key));
    const placed = new Set((yield* base.orchestrator.getThreadProjection(parentThreadId)).subagents
      .flatMap(t => t.fleet ? [t.fleet.key] : []));
    const received = (key: string) => brokerRequests().slice(from).filter(r => r.key === key).map(r => r.op);
    for (const id of decided) {
      if (placed.has(placementKey(id))) continue;
      const expected = expectedReserves.get(id)?.reserves ?? 1;
      expect(received(placementKey(id)), "request " + id + " stayed here").toEqual(Array(expected).fill("reserve"));
    }
    for (const key of seen)
      if (!keys.has(key) && !placed.has(key))
        expect(received(key), "a request for a key this laptop never decided").toEqual([]);
  }).pipe(Effect.orDie, Effect.ensuring(Effect.sync(() => expectedReserves.clear()))));
  const call = (...args: Parameters<typeof base.call>) => {
    const [name, input] = args;
    const decision = input as { readonly role?: string; readonly clientRequestId?: string };
    if (name === "delegate_task" && (decision.role === "research" || decision.role === "review")) {
      expect(decision.clientRequestId, "a placement decision the proof cannot check").toBeDefined();
      decided.add(decision.clientRequestId!);
    }
    return base.call(...args);
  };
  return { ...base, call };
});
/** A delegate that took T3's ordinary local path: a child here and no Fleet state at all. */
const expectOrdinary = (env: Laptop, id: NodeId) => taskOf(env, id).pipe(Effect.map(task => {
  expect(task.fleet, "Fleet state on a task that stayed here").toBeUndefined();
  expect(task.remoteChild).toBeUndefined();
  expect(task.childThreadId, "no child started here").not.toBeNull();
  return task;
}));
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
  const peer = yield* servePeer(descriptorOf(id, name, {runScopedThreadWait:true}), boxToolkitLayer(thread, undefined, id)).pipe(Effect.provide(ctx));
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
    yield* expectOrdinary(a, stayed);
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
    yield* expectOrdinary(a, stayed);
    const status = (yield* stateOf(key)).body;
    expect(status).toMatchObject({ state: "ran_locally", environment: laptop.environmentId });
    const verdicts = status.evidence.decision.verdicts;
    expect(Object.keys(verdicts).sort()).toEqual(["environment-east", "environment-laptop", "environment-west"]);
    expect(verdicts["environment-east"]).toBe("cpu");
    expect(verdicts["environment-west"]).toBe("cpu");
    expect(verdicts["environment-laptop"]).toHaveProperty("free");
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
    yield* sends(downKey, 0, "the broker is down, so no reserve reaches it");
    const [first, downMs] = yield* timed(submit(a, downKey).pipe(Effect.provideService(FetchHttpClient.Fetch, down)));
    yield* expectOrdinary(a, first);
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
    yield* expectOrdinary(a, second);
    expect(slowMs).toBeLessThan(5600);
    // The grant nobody launched stays held, and nothing more is sent for it.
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
      yield* expectOrdinary(a, id);
      expect(away).toBe(true);
      return id;
    }));
    const before = (yield* stateOf(key)).body;
    expect(before).toMatchObject({ state: "held", environment: "environment-east" });
    const restarted = yield* makeLaptop(db, offers, linking, Effect.void, home);
    yield* restarted.remote.start();
    console.info("Fleet proof: requests for a lost grant across a restart:", JSON.stringify(sentFor(key)));
    expect((yield* stateOf(key)).body.evidence, "the hold changed").toEqual(before.evidence);
    yield* expectOrdinary(restarted, stayed);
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
    yield* sends(key, 0, "the broker is away for the first call, and the retry returns its task");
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
const timedHere = (a: Laptop, reserves = 1, why = "") => Effect.gen(function* () {
  const key = crypto.randomUUID();
  if (reserves !== 1) yield* sends(key, reserves, why);
  const [id, ms] = yield* timed(submit(a, key));
  yield* expectOrdinary(a, id);
  return ms;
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
  return yield* timedHere(a, 0, "the token cannot be read, so no reserve is sent").pipe(Effect.ensuring(Effect.sync(() => {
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
    yield* sends(stayedKey, 0, "without this machine's reading no reserve is sent");
    const stayed = yield* submit(a, stayedKey).pipe(Effect.provideService(FetchHttpClient.Fetch, counted));
    failLaptopReads = 0;
    console.info("Fleet proof: reserves sent after a failed local read:", reserves);
    expect(reserves, "a reserve was sent without this machine's reading").toBe(0);
    yield* expectOrdinary(a, stayed);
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
    yield* expectOrdinary(a, yield* submit(a, first).pipe(Effect.provideService(FetchHttpClient.Fetch, unknown)));
    // A key Fleet already knows for another project.
    const second = crypto.randomUUID();
    yield* broker({ op: "reserve", key: placementKey(second), project: "example.org/other", model: "codex/gpt-5.4", samples: {} });
    yield* expectOrdinary(a, yield* submit(a, second));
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
    yield* expectOrdinary(a, stayed);
    const before = (yield* stateOf(key)).body;
    expect(before).toMatchObject({ state: "held", environment: "environment-east" });
    // The token rotates, so any further request from T3 would be refused before Fleet reads the key.
    yield* Effect.acquireRelease(
      Effect.sync(() => writeFileSync(tokenFile, "rotated-" + brokerToken)),
      () => Effect.sync(() => writeFileSync(tokenFile, brokerToken)));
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
    yield* sends(key, 2, "the first call and the retry with another model each decide once");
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
    const child = yield* expectOrdinary(a, (retry.structuredContent as { taskId: NodeId }).taskId);
    expect(child.modelSelection?.model).toBe("gpt-5.5");
    console.info("Fleet proof: requests for a retry with another model:", JSON.stringify(sentFor(key)));
    expect((yield* stateOf(key)).body.evidence, "the first hold changed").toEqual(before.evidence);
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
    yield* returnByHand(key, "environment-east");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet starts a delegate here once, late, while a link write holds the shared database's writer", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 1; laptopCpu = 0.1;
    const list = yield* peers(["east"]);
    // One file, as on a real server: the link store and task creation share T3's one writer.
    const file = join(mkdtempSync(join(tmpdir(), "fleet-laptop-db-")), "state.sqlite");
    const shared = yield* SqlitePersistence.layerFromPath(file).pipe(Layer.provide(NodeServices.layer), Layer.build);
    const offers = yield* SubscriptionRef.make<ReadonlyArray<ProviderContinuationRequests.ProviderContinuationRequest>>([]);
    const linking = yield* layerLinkingEnvironment(laptop, ServerSecretStore.layer, Layer.succeedContext(shared)).pipe(Layer.build);
    const a = yield* makeLaptop(shared, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const stale = "2026-01-01T00:00:00.000Z";
    yield* setLinkRow(linking, "environment-east", { ...(yield* linkRow(linking, "environment-east")), last_reached_at: stale });
    // From here on, any update of a link holds the writer for seconds, inside the write itself.
    const observer = yield* Effect.acquireRelease(Effect.sync(() => new DatabaseSync(file)), db => Effect.sync(() => db.close()));
    observer.exec("PRAGMA busy_timeout = 20000");
    observer.exec("CREATE TABLE fleet_burn(x)");
    observer.exec("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 700) INSERT INTO fleet_burn SELECT x FROM n");
    observer.exec(`CREATE TRIGGER fleet_hold_writer AFTER UPDATE ON peer_environment_links BEGIN
      SELECT count(*) FROM fleet_burn a, fleet_burn b, fleet_burn c WHERE a.x + b.x + c.x >= 0; END`);
    const key = crypto.randomUUID();
    yield* sends(key, 0, "the link write that had begun finishes past the deadline, so no reserve is sent");
    const [id, ms] = yield* timed(submit(a, key));
    // The deadline does not bound a write that has begun: the delegate starts late, here, once.
    console.info("Link write holding the writer: delegate_task (ms)", ms);
    yield* expectOrdinary(a, id);
    expect((yield* a.orchestrator.getThreadProjection(parentThreadId)).subagents).toHaveLength(1);
    // Nothing the read learned is lost.
    yield* linkRow(linking, "environment-east").pipe(
      Effect.repeat({ until: row => row.last_reached_at !== stale, schedule: Schedule.spaced("100 millis") }),
      Effect.timeout("20 seconds"));
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 60000,
);

it.live("Fleet samples a healthy peer for queued work after four peers stall", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    // Four peers whose links answer but whose machine reads take 8 s, linked before east.
    const list = yield* peers(["a1", "a2", "a3", "a4", "east"]);
    for (const name of ["a1", "a2", "a3", "a4"]) slowPeers.set("environment-" + name, 8000);
    yield* Effect.addFinalizer(() => Effect.sync(() => slowPeers.clear()));
    const east = list.find(p => p.name === "east")!.thread;
    const launches = yield* Queue.unbounded<string>();
    yield* Ref.set(east.afterLaunch, Queue.offer(launches, "east").pipe(Effect.asVoid));
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const older = yield* queueAsOlderPatch(a);
    yield* a.remote.start().pipe(Effect.provideService(Scope.Scope, yield* Effect.scope));
    expect(yield* Queue.take(launches).pipe(Effect.timeout("25 seconds"))).toEqual("east");
    yield* finishPeer(east);
    expect(yield* taskResult(a, older)).toMatchObject({ status: "completed" });
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 60000,
);

it.live("Fleet starts no peer read when its link list arrives after the sampling bound", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    // The list read wakes 10 ms before the bound and holds the event loop past it.
    Object.assign(linksRead, { sleepMs: FleetPlacement.SAMPLE_BUDGET_MS - 10, holdMs: 40 });
    yield* Effect.addFinalizer(() => Effect.sync(() => Object.assign(linksRead, { sleepMs: 0, holdMs: 0 })));
    const before = peerCalls;
    const [id, ms] = yield* timed(submit(a, crypto.randomUUID()));
    console.info("Link list after the bound: delegate_task (ms)", ms, "peer calls", peerCalls - before);
    expect(peerCalls - before, "a peer read started after the bound").toBe(0);
    yield* expectOrdinary(a, id);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet starts a delegate here when a ran_locally reply arrives at the edge of the deadline", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 1; laptopCpu = 0.1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const edge: typeof fetch = async (url, init) => {
      const reply = await fetch(url, init);
      if (String(url) === server) await new Promise(resolve => setTimeout(resolve, 4800));
      return reply;
    };
    const [id, ms] = yield* timed(submit(a, crypto.randomUUID()).pipe(Effect.provideService(FetchHttpClient.Fetch, edge)));
    console.info("Edge reply (ms)", ms);
    expect(ms).toBeLessThan(5600);
    yield* expectOrdinary(a, id);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet places on a fast peer when another peer's read stalls", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east", "west"]);
    const launches = yield* Queue.unbounded<string>();
    for (const { name, thread } of list) yield* Ref.set(thread.afterLaunch, Queue.offer(launches, name).pipe(Effect.asVoid));
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    slowPeers.set("environment-west", 8000);
    yield* Effect.addFinalizer(() => Effect.sync(() => slowPeers.clear()));
    const key = crypto.randomUUID();
    const [placed, ms] = yield* timed(submit(a, key));
    console.info("East fast, west stalled: delegate_task (ms)", ms);
    expect((yield* taskOf(a, placed)).fleet, "nothing was placed").toBeDefined();
    expect(yield* Queue.take(launches)).toEqual("east");
    expect(ms).toBeGreaterThanOrEqual(FleetPlacement.SAMPLE_BUDGET_MS);
    expect(ms).toBeLessThan(FleetPlacement.SAMPLE_BUDGET_MS + 1000);
    expect((yield* stateOf(key)).body.evidence.decision.verdicts["environment-west"]).toBe("missing");
    yield* finishPeer(list[0]!.thread);
    expect(yield* taskResult(a, placed)).toMatchObject({ status: "completed" });
    expect((yield* settleTo(key, ["finished"])).body.state).toBe("finished");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet lets a queued retry through when the first call is interrupted as its task is recorded", () =>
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
    const retry = yield* Deferred.make<Fiber.Fiber<NodeId, unknown>>();
    const handler = yield* Deferred.make<Fiber.Fiber<unknown, unknown>>();
    // Once the task is recorded, on the first call's own fiber: queue a retry, which waits for
    // the request's turn, and interrupt that fiber on its way to giving the turn up.
    afterRemoteRecord = Effect.withFiber(fiber => Effect.gen(function* () {
      afterRemoteRecord = Effect.void;
      yield* Deferred.succeed(handler, fiber);
      yield* Deferred.succeed(retry, yield* submit(a, key).pipe(Effect.forkDetach));
      yield* Effect.forkDetach(Fiber.interrupt(fiber));
    }));
    yield* Effect.addFinalizer(() => Effect.sync(() => { afterRemoteRecord = Effect.void; }));
    // The first call yields after every step, so the interrupt reaches it inside the call. Its
    // caller then gets no reply, so the wait for it is cut short.
    yield* a.call("delegate_task", { task: "Read the repository and summarize it.", role: "research", clientRequestId: key })
      .pipe(Effect.provideService(Scheduler.MaxOpsBeforeYield, 1), Effect.timeout("3 seconds"), Effect.exit);
    const ended = yield* Deferred.await(handler).pipe(Effect.flatMap(Fiber.await), Effect.timeout("2 seconds"));
    expect(Exit.hasInterrupts(ended), "the first call was never interrupted").toBe(true);
    const retried = yield* Fiber.join(yield* Deferred.await(retry)).pipe(Effect.timeout("5 seconds"));
    expect(yield* Queue.take(launches)).toEqual("east");
    expect((yield* taskOf(a, retried)).fleet, "the retry made another task").toBeDefined();
    expect((yield* a.orchestrator.getThreadProjection(parentThreadId)).subagents).toHaveLength(1);
    yield* finishPeer(list[0]!.thread);
    expect(yield* taskResult(a, retried)).toMatchObject({ status: "completed" });
    expect((yield* settleTo(key, ["finished"])).body.state).toBe("finished");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet gives the request's turn back when a call that stayed here is interrupted", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const down: typeof fetch = async (url, init) =>
      String(url) === server ? Promise.reject(new TypeError("fetch failed")) : fetch(url, init);
    const key = crypto.randomUUID();
    yield* sends(key, 0, "the broker is down for both calls");
    const handler = yield* Deferred.make<Fiber.Fiber<unknown, unknown>>();
    // The first call holds the request's turn at its local accept, and is interrupted there.
    beforeLocalAccept = Effect.withFiber(fiber => Effect.gen(function* () {
      yield* Deferred.succeed(handler, fiber);
      yield* Effect.sleep("600 millis");
      yield* Effect.forkDetach(Fiber.interrupt(fiber));
    }));
    yield* Effect.addFinalizer(() => Effect.sync(() => { beforeLocalAccept = Effect.void; }));
    const call = (reply: Deferred.Deferred<Exit.Exit<NodeId, unknown>>) => submit(a, key).pipe(
      Effect.provideService(FetchHttpClient.Fetch, down), Effect.exit, Effect.flatMap(e => Deferred.succeed(reply, e)));
    const first = yield* Deferred.make<Exit.Exit<NodeId, unknown>>();
    yield* call(first).pipe(Effect.provideService(Scheduler.MaxOpsBeforeYield, 1), Effect.timeout("3 seconds"),
      Effect.ignore, Effect.forkDetach);
    // The second call starts while the first holds the turn, and must get it back.
    yield* Effect.sleep("200 millis");
    beforeLocalAccept = Effect.void;
    const second = yield* Deferred.make<Exit.Exit<NodeId, unknown>>();
    yield* call(second).pipe(Effect.forkDetach);
    const id = yield* Deferred.await(second).pipe(Effect.timeout("5 seconds"), Effect.flatten);
    yield* expectOrdinary(a, id);
    expect((yield* a.orchestrator.getThreadProjection(parentThreadId)).subagents).toHaveLength(1);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet launches a new task's grant when the startup scan sees the task first", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const launches = yield* Queue.unbounded<string>();
    yield* Ref.set(list[0]!.thread.afterLaunch, Queue.offer(launches, "east").pipe(Effect.asVoid));
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const scope = yield* Effect.scope;
    // The scan runs the moment the task is recorded, and its follower gets time to act.
    afterRemoteRecord = Effect.gen(function* () {
      afterRemoteRecord = Effect.void;
      yield* a.remote.start().pipe(Effect.provideService(Scope.Scope, scope));
      yield* Effect.sleep("300 millis");
    });
    yield* Effect.addFinalizer(() => Effect.sync(() => { afterRemoteRecord = Effect.void; }));
    const key = crypto.randomUUID();
    const placed = yield* submit(a, key);
    expect(yield* Queue.take(launches).pipe(Effect.timeout("6 seconds"))).toEqual("east");
    yield* finishPeer(list[0]!.thread);
    expect(yield* taskResult(a, placed)).toMatchObject({ status: "completed" });
    expect((yield* settleTo(key, ["finished"])).body.state).toBe("finished");
    expect(yield* Queue.size(launches)).toBe(0);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

/** The laptop's stored row for a link, in its link store. */
type Linking = Effect.Success<ReturnType<typeof newLaptop>>["linking"];
const linkRow = (linking: Linking, environmentId: string) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    const rows = yield* sql<{ expires_at: string; last_reached_at: string | null; label: string }>`
      SELECT expires_at, last_reached_at, label FROM peer_environment_links WHERE environment_id = ${environmentId}`;
    return rows[0]!;
  }).pipe(Effect.provide(linking), Effect.orDie);
/** Sets the laptop's stored row for a link, as if the peer had told it something else before. */
const setLinkRow = (linking: Linking, environmentId: string,
  row: { readonly expires_at: string; readonly last_reached_at: string; readonly label: string }) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    yield* sql`UPDATE peer_environment_links SET expires_at = ${row.expires_at},
      last_reached_at = ${row.last_reached_at}, label = ${row.label} WHERE environment_id = ${environmentId}`;
  }).pipe(Effect.provide(linking), Effect.orDie);

it.live("Fleet launches on a peer whose link was renewed during sampling, after the old expiry passed", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const launches = yield* Queue.unbounded<string>();
    yield* Ref.set(list[0]!.thread.afterLaunch, Queue.offer(launches, "east").pipe(Effect.asVoid));
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    // The laptop holds an expiry 1.5 s away. The peer's answers carry the later one it renewed to.
    const renewed = yield* linkRow(linking, "environment-east");
    yield* setLinkRow(linking, "environment-east", { ...renewed,
      expires_at: new Date(Date.now() + 1500).toISOString(), last_reached_at: "2026-01-01T00:00:00.000Z" });
    // The grant arrives after the old expiry has passed.
    const slow: typeof fetch = async (url, init) => {
      const reply = await fetch(url, init);
      if (String(url) === server) await new Promise(resolve => setTimeout(resolve, 2000));
      return reply;
    };
    const key = crypto.randomUUID();
    const placed = yield* submit(a, key).pipe(Effect.provideService(FetchHttpClient.Fetch, slow));
    expect((yield* taskOf(a, placed)).fleet, "nothing was placed").toBeDefined();
    expect(yield* Queue.take(launches).pipe(Effect.timeout("6 seconds"))).toEqual("east");
    expect(Math.abs(Date.parse((yield* linkRow(linking, "environment-east")).expires_at) - Date.parse(renewed.expires_at)))
      .toBeLessThan(1000);
    yield* finishPeer(list[0]!.thread);
    expect(yield* taskResult(a, placed)).toMatchObject({ status: "completed" });
    expect((yield* settleTo(key, ["finished"])).body.state).toBe("finished");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet stores what sampling learned about a link after a decision to stay here", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 1; laptopCpu = 0.1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const reported = yield* linkRow(linking, "environment-east");
    const stale = { expires_at: new Date(Date.now() + 600_000).toISOString(),
      last_reached_at: "2026-01-01T00:00:00.000Z", label: "an older name" };
    yield* setLinkRow(linking, "environment-east", stale);
    const started = new Date().toISOString();
    const id = yield* submit(a, crypto.randomUUID());
    yield* expectOrdinary(a, id);
    // Written after the ordinary task, without the delegate waiting for it.
    const stored = yield* linkRow(linking, "environment-east").pipe(
      Effect.repeat({ until: row => row.last_reached_at !== stale.last_reached_at, schedule: Schedule.spaced("50 millis") }),
      Effect.timeout("3 seconds"));
    // The peer's answer carries its expiry to the millisecond, and pairing stored it rounded.
    expect(Math.abs(Date.parse(stored.expires_at) - Date.parse(reported.expires_at))).toBeLessThan(1000);
    expect(stored.label).toEqual("east");
    expect(stored.last_reached_at! >= started, "last reached before the decision").toBe(true);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet stays here without a reserve when this machine's sample completes after the sampling bound", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    // The read wakes 10 ms before the bound and holds the event loop past it, so its answer
    // is ready before the bound's own timer can run.
    Object.assign(laptopRead, { sleepMs: FleetPlacement.SAMPLE_BUDGET_MS - 10, holdMs: 40 });
    yield* Effect.addFinalizer(() => Effect.sync(() => Object.assign(laptopRead, { sleepMs: 0, holdMs: 0 })));
    const key = crypto.randomUUID();
    yield* sends(key, 0, "this machine's sample came after the bound, so no reserve is sent");
    const [id, ms] = yield* timed(submit(a, key));
    console.info("Own sample after the bound: delegate_task (ms)", ms);
    yield* expectOrdinary(a, id);
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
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
    yield* expectOrdinary(a, id);
    expect((yield* stateOf(key)).body).toMatchObject({ state: "held", environment: "environment-east" });
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
    yield* returnByHand(key, "environment-east");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

/** The broker's board, read with the operator's token. */
const board = Effect.promise(() => realFetch(direct + "?limit=500", { headers: { authorization: "Bearer " + brokerToken } })
  .then(r => r.json() as Promise<{ now_ms: number; holds: Record<string, string>;
    requests: ReadonlyArray<{ key: string; state: string; environment: string | null; decided_ms: number }> }>));
it.live("Fleet lists a lost grant's key on its board, and T3 shows no key for the delegate", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const list = yield* peers(["east"]);
    const { offers, db, linking } = yield* newLaptop();
    const a = yield* makeLaptop(db, offers, linking);
    yield* linkAll(a, list);
    yield* seedParent(a);
    const key = crypto.randomUUID();
    const id = yield* submit(a, key).pipe(Effect.provideService(FetchHttpClient.Fetch, losingFirstReply()));
    yield* expectOrdinary(a, id);
    expect((yield* a.call("task_status", { taskId: id })).structuredContent).not.toHaveProperty("placementKey");
    expect((yield* board).holds).toEqual({ [placementKey(key)]: "environment-east" });
    expect((yield* board).requests.find(r => r.key === placementKey(key))?.decided_ms).toBeTypeOf("number");
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
    yield* returnByHand(key, "environment-east");
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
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
      Layer.build(Layer.fresh(NodeHttpServer.layerTest)).pipe(Effect.flatMap(ctx => servePeer(descriptorOf(id, id, {runScopedThreadWait:true}), boxToolkitLayer(thread,undefined,id)).pipe(Effect.provide(ctx))));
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
      yield* expectOrdinary(a, overflow[0]!.id);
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
