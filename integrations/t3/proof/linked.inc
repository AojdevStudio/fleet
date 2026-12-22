
// A parent that another linked environment started. Before it places, this machine reads the
// thread that launched it, over its own real link to that environment.
const fullAccess = { sessionId: "mcp-session:macbook", label: "MacBook", access: "full-access" as const };
const starter = { environmentId: EnvironmentId.make("environment-west"), threadId: ThreadId.make("thread:box"), title: "Started there" };
const byPerson = { createdBy: "user", creationSource: "web", parentThreadId: null, relationshipToParent: null };
/** The parent's first message as the link recorded it. A launch gives it the thread's own ID. */
const seedLinkedMessage = (a: Laptop, linkedSender: typeof starter | undefined, id: string, createdBy: "agent" | "user") => Effect.gen(function* () {
  const now = yield* DateTime.now;
  yield* a.sink.write({
    commandId: CommandId.make("command:seed-message:laptop-parent"),
    events: [{
      id: EventId.make("event:seed-message:laptop-parent"),
      type: "message.updated",
      threadId: parentThreadId,
      occurredAt: now,
      payload: {
        id: MessageId.make(id), threadId: parentThreadId, runId: null, nodeId: null,
        createdBy, creationSource: createdBy === "agent" ? "mcp" : "web", role: "user", text: "Review this.", attachments: [],
        ...(linkedSender === undefined ? {} : { linkedSender }),
        streaming: false, createdAt: now, updatedAt: now,
      },
    }],
  });
});
const linkedParent = (stamp: object, origin: object | undefined, sender: typeof starter | undefined, messageId: string = parentThreadId, createdBy: "agent" | "user" = "agent") =>
  Effect.gen(function* () {
    peerCpu = 0.1; laptopCpu = 1;
    parentStamp = stamp; originThread = origin; originReads = 0;
    yield* Effect.addFinalizer(() => Effect.sync(() => { parentStamp = {}; originThread = undefined; }));
    const list = yield* peers(["east", "west"]);
    // The thread that launched the parent exists on west, which is too slow to be placed on.
    yield* Ref.set(list[1]!.thread.launched, starter.threadId);
    slowPeers.set("environment-west", 8000);
    yield* Effect.addFinalizer(() => Effect.sync(() => slowPeers.clear()));
    const { a, launches } = yield* laptopWith(list);
    yield* seedLinkedMessage(a, sender, messageId, createdBy);
    return { a, launches, east: list[0]!.thread };
  });

it.live("Fleet places a delegate of a thread that a person's thread launched over a full-access link, and frees the slot", () =>
  Effect.scoped(Effect.gen(function* () {
    const { a, launches, east } = yield* linkedParent({ linkOrigin: fullAccess }, byPerson, starter);
    yield* placeOnEast(a, launches, east, crypto.randomUUID());
    expect(originReads).toBe(1);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet returns the placed task to a retry when the linked parent's origin no longer qualifies", () =>
  Effect.scoped(Effect.gen(function* () {
    const { a, launches, east } = yield* linkedParent({ linkOrigin: fullAccess }, byPerson, starter);
    const key = crypto.randomUUID();
    const placed = yield* placeOnEast(a, launches, east, key);
    originThread = { createdBy: "agent" };
    expect(yield* submit(a, key), "the retry started a second child").toEqual(placed);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

const child = { ...starter, title: "Its parent" };
for (const [why, stamp, origin, sender, reads] of [
  ["an agent's thread launched it there", { linkOrigin: fullAccess }, { ...byPerson, createdBy: "agent", creationSource: "mcp" }, starter, 1],
  ["a placed child launched it there", { linkOrigin: fullAccess }, { ...byPerson, delegatedFrom: child }, starter, 1],
  ["a subagent launched it there", { linkOrigin: fullAccess }, { ...byPerson, parentThreadId: "thread:p", relationshipToParent: "subagent" }, starter, 1],
  ["the answer names another thread", { linkOrigin: fullAccess }, { ...byPerson, threadId: "thread:other" }, starter, 1],
  ["no thread there is named", { linkOrigin: fullAccess }, byPerson, undefined, 0],
  ["this machine has no link to that environment", { linkOrigin: fullAccess }, byPerson, { ...starter, environmentId: EnvironmentId.make("environment-gone") }, 0],
  ["it names this machine as its origin", { linkOrigin: fullAccess }, byPerson, { ...starter, environmentId: laptop.environmentId }, 0],
  ["its link is below full access", { linkOrigin: { ...fullAccess, access: "auto" } }, byPerson, starter, 0],
  ["its link recorded no access", { linkOrigin: { sessionId: "s", label: "Old" } }, byPerson, starter, 0],
  ["it is a placed child itself", { linkOrigin: fullAccess, delegatedFrom: child }, byPerson, starter, 0],
] as const)
  it.live(`Fleet keeps a linked parent's delegate here and asks the broker nothing when ${why}`, () =>
    Effect.scoped(Effect.gen(function* () {
      const { a } = yield* linkedParent(stamp, origin, sender);
      const key = crypto.randomUUID();
      yield* sends(key, 0, "this parent may not place its delegates");
      yield* expectOrdinary(a, yield* submit(a, key));
      expect(originReads).toBe(reads);
    }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
  );

it.live("Fleet keeps a linked parent's delegate here when it was launched idle and someone else wrote to it first", () =>
  Effect.scoped(Effect.gen(function* () {
    // The seeded run's own message, which a person's thread sent after the launch.
    const { a } = yield* linkedParent({ linkOrigin: fullAccess }, byPerson, starter, "message:seed-user:laptop-parent");
    const key = crypto.randomUUID();
    yield* sends(key, 0, "the launcher is unknown");
    yield* expectOrdinary(a, yield* submit(a, key));
    expect(originReads).toBe(0);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet keeps a linked parent's delegate here when a client wrote the message that names its launcher", () =>
  Effect.scoped(Effect.gen(function* () {
    // A client's message can carry the thread's ID and any sender. The server stamps it as a person's.
    const { a } = yield* linkedParent({ linkOrigin: fullAccess }, byPerson, starter, parentThreadId, "user");
    const key = crypto.randomUUID();
    yield* sends(key, 0, "only a launch names the launcher");
    yield* expectOrdinary(a, yield* submit(a, key));
    expect(originReads).toBe(0);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

it.live("Fleet keeps a linked parent's delegate here when its origin answers after the bound", () =>
  Effect.scoped(Effect.gen(function* () {
    const { a } = yield* linkedParent({ linkOrigin: fullAccess }, byPerson, starter);
    // The answer lands past 2 seconds while the timeout's own callback is still waiting to run.
    originHoldMs = 2050;
    yield* Effect.addFinalizer(() => Effect.sync(() => { originHoldMs = 0; }));
    const key = crypto.randomUUID();
    yield* sends(key, 0, "the origin answered too late");
    yield* expectOrdinary(a, yield* submit(a, key));
    expect(originReads).toBe(1);
  }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
);

for (const [parent, stamp] of [["a linked parent", { linkOrigin: fullAccess }], ["a parent here", {}]] as const)
  it.live(`Fleet leaves a delegate that names a provider and no model to T3's ordinary path, for ${parent}`, () =>
    Effect.scoped(Effect.gen(function* () {
      const { a } = yield* linkedParent(stamp, byPerson, starter);
      // The implementation role never uses placement, so it shows what T3 itself answers.
      const ask = (role: "research" | "implementation") => Effect.gen(function* () {
        const key = crypto.randomUUID();
        if (role === "research") yield* sends(key, 0, "no model to place");
        const reply = yield* a.call("delegate_task", {
          task: "Read the repository.", role, clientRequestId: key, target: { providerInstanceId: "claude-box" },
        });
        const { code, message } = JSON.parse((reply.content[0] as { text: string }).text) as { code?: string; message?: string };
        return { isError: reply.isError, code, message };
      });
      expect(yield* ask("research")).toEqual(yield* ask("implementation"));
      expect(originReads).toBe(0);
    }).pipe(Effect.provide(NodeHttpServer.layerTest))), 30000,
  );
