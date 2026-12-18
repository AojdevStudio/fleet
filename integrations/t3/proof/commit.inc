
// Peers fetch the parent's commit. A peer qualifies when its repository holds the commit, on any
// branch, clean or dirty, and the child runs in a new worktree at that commit.
const gitIn = (cwd: string, ...args: string[]) => execFileSync("git", args, { cwd, encoding: "utf8" }).trim();
const holds = (cwd: string, commit: string) => {
  try { gitIn(cwd, "cat-file", "-e", commit + "^{commit}"); return true; } catch { return false; }
};
/** Fetches east's remote served, as the remote logged them. */
const eastFetches = () => {
  try { return readFileSync(process.env.FLEET_EAST_FETCHES!, "utf8").split("\n").filter(Boolean).length; } catch { return 0; }
};
/** The laptop moves to a new commit, pushed to the shared remote when asked. Undone after the case. */
const laptopCommit = (push: boolean) => Effect.acquireRelease(Effect.sync(() => {
  const fixture = process.env.FLEET_FIXTURE!;
  gitIn(fixture, "commit", "-q", "--allow-empty", "-m", crypto.randomUUID());
  if (push) gitIn(fixture, "push", "-q", gitIn(process.env.FLEET_PEER!, "remote", "get-url", "origin"), "HEAD:refs/heads/pushed");
  return gitIn(fixture, "rev-parse", "HEAD");
}), () => Effect.sync(() => {
  const fixture = process.env.FLEET_FIXTURE!;
  gitIn(fixture, "reset", "-q", "--hard", "HEAD~1");
  if (push) gitIn(fixture, "push", "-q", gitIn(process.env.FLEET_PEER!, "remote", "get-url", "origin"), ":refs/heads/pushed");
}));
/** The launch a placed child's peer must be asked for. */
const worktreeAt = (commit: string, clientRequestId: string) =>
  ({ type: "worktree", baseRef: commit, branch: "fleet-" + placementKey(clientRequestId), startFromOrigin: false });
/** A laptop with every peer linked and its parent seeded, and the peers' launches counted. */
const laptopWith = (list: ReadonlyArray<{ peer: Parameters<typeof linkTo>[1]; thread: BoxThread }>) => Effect.gen(function* () {
  const { offers, db, linking } = yield* newLaptop();
  const a = yield* makeLaptop(db, offers, linking);
  yield* linkAll(a, list);
  yield* seedParent(a);
  const launches = yield* Queue.unbounded<void>();
  for (const { thread } of list) yield* Ref.set(thread.afterLaunch, Queue.offer(launches, undefined).pipe(Effect.asVoid));
  return { a, launches };
});
/** Places a delegate on east and ends its child there with this status. */
const placeOnEast = (a: Laptop, launches: Queue.Queue<void>, east: BoxThread, key: string,
  status: "completed" | "failed" = "completed") => Effect.gen(function* () {
  lastLaunch = undefined;
  const placed = yield* submit(a, key);
  expect((yield* taskOf(a, placed)).fleet?.key).toEqual(placementKey(key));
  yield* Queue.take(launches).pipe(Effect.timeout("5 seconds"));
  if (status === "failed") yield* Ref.set(east.error, "Setup script exited with 1.");
  else yield* Ref.set(east.reply, "Confirmed terminal result");
  yield* Ref.set(east.status, status);
  yield* Deferred.succeed(east.finished, undefined);
  expect(yield* taskResult(a, placed)).toMatchObject({ status });
  const task = yield* taskOf(a, placed);
  expect(task.remoteChild?.environmentId).toEqual("environment-east");
  expect(task.childThreadId, "no child started here").toBeNull();
  expect((yield* settleTo(key, ["finished"])).body.state).toEqual("finished");
  return placed;
});

it.live("Fleet places on a peer whose checkout is dirty and on another branch, in a worktree at the parent's commit", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const east = process.env.FLEET_PEER!;
    const commit = gitIn(process.env.FLEET_FIXTURE!, "rev-parse", "HEAD");
    yield* Effect.acquireRelease(Effect.sync(() => {
      gitIn(east, "checkout", "-q", "-b", "elsewhere");
      gitIn(east, "commit", "-q", "--allow-empty", "-m", "elsewhere");
      writeFileSync(join(east, "dirty.txt"), "x");
    }), () => Effect.sync(() => {
      rmSync(join(east, "dirty.txt"));
      gitIn(east, "checkout", "-q", "-");
      gitIn(east, "branch", "-q", "-D", "elsewhere");
    }));
    const list = yield* peers(["east"]);
    const { a, launches } = yield* laptopWith(list);
    const key = crypto.randomUUID();
    yield* placeOnEast(a, launches, list[0]!.thread, key);
    expect(lastLaunch).toEqual({ projectId: boxProject, workspaceStrategy: worktreeAt(commit, key) });
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet stays here for a pushed commit a peer lacks, the peer fetches it, and the next delegate is placed", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const east = process.env.FLEET_PEER!;
    const commit = yield* laptopCommit(true);
    expect(holds(east, commit)).toBe(false);
    const list = yield* peers(["east"]);
    const { a, launches } = yield* laptopWith(list);
    const fetches = eastFetches();
    yield* expectOrdinary(a, yield* submit(a, crypto.randomUUID()));
    yield* Effect.sync(() => holds(east, commit)).pipe(
      Effect.repeat({ until: Boolean, schedule: Schedule.spaced("50 millis") }), Effect.timeout("5 seconds"));
    expect(eastFetches() - fetches).toBe(1);
    // East's checkout and refs stay where they were: the fetch adds objects only.
    expect(gitIn(east, "rev-parse", "HEAD")).not.toBe(commit);
    expect(gitIn(east, "for-each-ref", "--contains", commit)).toBe("");
    // The shared sample expires after 500 ms.
    yield* Effect.sleep("600 millis");
    const key = crypto.randomUUID();
    yield* placeOnEast(a, launches, list[0]!.thread, key);
    expect(lastLaunch).toEqual({ projectId: boxProject, workspaceStrategy: worktreeAt(commit, key) });
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet keeps a delegate here on an unpushed commit, and each decision costs the peer one failed fetch", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const east = process.env.FLEET_PEER!;
    const commit = yield* laptopCommit(false);
    const list = yield* peers(["east"]);
    const { a } = yield* laptopWith(list);
    const fetches = eastFetches();
    yield* expectOrdinary(a, yield* submit(a, crypto.randomUUID()));
    yield* Effect.sleep("600 millis");
    yield* expectOrdinary(a, yield* submit(a, crypto.randomUUID()));
    yield* Effect.sleep("500 millis");
    expect(eastFetches() - fetches).toBe(2);
    expect(holds(east, commit)).toBe(false);
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

const inspectTool = Tool.make("t3_fleet_inspect", {
  parameters: OrchestratorMcpCapabilitiesInput,
  success: OrchestratorMcpCapabilitiesResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
});
it.live("Fleet starts no fetch on a peer for a read-only caller's inspect, and one for a full-access caller's", () =>
  Effect.scoped(Effect.gen(function* () {
    const east = process.env.FLEET_PEER!;
    const commit = yield* laptopCommit(true);
    const list = yield* peers(["east"]);
    const inspectAs = (access: "read-only" | "full-access") => Effect.scoped(Effect.gen(function* () {
      const { offers, db, linking } = yield* newLaptop();
      const a = yield* makeLaptopBase(db, offers, linking);
      yield* linkTo(a.links, list[0]!.peer, access);
      yield* seedParent(a);
      const fetches = eastFetches();
      const reply = yield* a.forwarding.call(parentScope as McpInvocationContext.McpThreadInvocationScope, inspectTool, EnvironmentId.make("environment-east"),
        { fleetProjectId: boxProject, fleetCommit: commit });
      yield* Effect.sleep("1 second");
      return { reply, fetched: eastFetches() - fetches };
    }));
    const readOnly = yield* inspectAs("read-only");
    expect(readOnly.reply).toHaveProperty("providers");
    expect(readOnly.reply).not.toHaveProperty("fleetCommit");
    expect(readOnly.fetched).toBe(0);
    expect(holds(east, commit)).toBe(false);
    const full = yield* inspectAs("full-access");
    expect(full.reply).not.toHaveProperty("fleetCommit");
    expect(full.fetched).toBe(1);
    expect(holds(east, commit)).toBe(true);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet never places on a peer that answers as the older patch", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    yield* Effect.acquireRelease(Effect.sync(() => { oldPeer = "environment-east"; }), () => Effect.sync(() => { oldPeer = undefined; }));
    const list = yield* peers(["east"]);
    const { a } = yield* laptopWith(list);
    yield* expectOrdinary(a, yield* submit(a, crypto.randomUUID()));
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet places on a peer whose project is a fork with this repository as origin, and prefers a canonical match", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    yield* Effect.acquireRelease(Effect.sync(() => { forkPeer = "environment-east"; }),
      () => Effect.sync(() => { forkPeer = undefined; forkAlsoCanonical = false; }));
    const commit = gitIn(process.env.FLEET_FIXTURE!, "rev-parse", "HEAD");
    for (const canonical of [false, true]) yield* Effect.scoped(Effect.gen(function* () {
      forkAlsoCanonical = canonical;
      const list = yield* peers(["east"]);
      const { a, launches } = yield* laptopWith(list);
      const key = crypto.randomUUID();
      yield* placeOnEast(a, launches, list[0]!.thread, key);
      expect(lastLaunch).toEqual({ projectId: boxProject, workspaceStrategy: worktreeAt(commit, key) });
    }));
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet fails a delegate and returns its slot when the peer loses the commit before the launch", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const east = process.env.FLEET_PEER!;
    const commit = yield* laptopCommit(true);
    // East holds the commit as a loose object that no ref reaches, so a prune removes it.
    gitIn(east, "fetch", "-q", "--no-write-fetch-head", "origin", commit);
    expect(holds(east, commit)).toBe(true);
    yield* Effect.acquireRelease(Effect.sync(() => {
      beforeRemoteRecord = Effect.sync(() => {
        gitIn(east, "-c", "gc.reflogExpireUnreachable=now", "gc", "-q", "--prune=now");
      });
    }), () => Effect.sync(() => { beforeRemoteRecord = Effect.void; }));
    const list = yield* peers(["east"]);
    const { a } = yield* laptopWith(list);
    const key = crypto.randomUUID();
    const placed = yield* submit(a, key);
    expect((yield* taskOf(a, placed)).fleet?.key).toEqual(placementKey(key));
    expect(yield* taskResult(a, placed)).toMatchObject({ status: "failed", result: "The requested checkout changed before launch." });
    expect((yield* taskOf(a, placed)).childThreadId, "no child started here").toBeNull();
    expect(holds(east, commit)).toBe(false);
    expect((yield* settleTo(key, ["withdrawn"])).body.state).toEqual("withdrawn");
    expect(yield* Ref.get(list[0]!.thread.launched)).toBeNull();
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet fails a delegate whose run on the peer fails during worktree setup, and the broker holds nothing for it", () =>
  Effect.scoped(Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    const commit = gitIn(process.env.FLEET_FIXTURE!, "rev-parse", "HEAD");
    const list = yield* peers(["east"]);
    const { a, launches } = yield* laptopWith(list);
    const key = crypto.randomUUID();
    yield* placeOnEast(a, launches, list[0]!.thread, key, "failed");
    expect(lastLaunch).toEqual({ projectId: boxProject, workspaceStrategy: worktreeAt(commit, key) });
    expect((yield* board).holds).not.toHaveProperty(placementKey(key));
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 20000,
);

it.live("Fleet reads clean and dirty revisions reliably under concurrent yielding", () =>
  Effect.scoped(Effect.gen(function* () {
    const fixture = process.env.FLEET_FIXTURE!;
    const commit = gitIn(fixture, "rev-parse", "HEAD");
    const reads = Effect.forEach(Array.from({ length: 64 }), () => Effect.exit(FleetPlacement.cleanRevision(fixture)),
      { concurrency: 32 }).pipe(Effect.provideService(Scheduler.MaxOpsBeforeYield, 1));
    const clean = yield* reads;
    expect(clean.map(e => Exit.isSuccess(e) ? e.value : "failed")).toEqual(clean.map(() => commit));
    yield* Effect.acquireRelease(Effect.sync(() => writeFileSync(join(fixture, "dirty.txt"), "x")),
      () => Effect.sync(() => rmSync(join(fixture, "dirty.txt"))));
    const dirty = yield* reads;
    expect(dirty.filter(e => !Exit.isFailure(e)), "a dirty checkout read as clean").toEqual([]);
  })), 20000,
);
