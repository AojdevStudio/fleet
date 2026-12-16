
// The one decision, for any reply or failure and any elapsed time. Launches and matching targets
// are drawn often, so the cases that may place on a peer are well covered.
const decideUnderTest = FleetPlacement.decide;
const kinds = ["launch", "launch", "launch", "launch", "none", "none", "none",
  "held", "finished", "waiting", "withdrawn", "ran_locally"] as const;
const envs = ["environment-laptop", "environment-east", "environment-west"] as const;
const index = (max: number) => Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: max }));

// Peer only for this call's own launch, inside the deadline, for another machine, for the
// provider and model asked for, to a peer this call sampled. Every other reply, and no reply
// at all (a refusal, an error, a timeout, an unreadable answer), stays here.
it.effect.prop("Fleet decides a peer only for a launch elsewhere inside the budget", {
  kind: index(kinds.length - 1),
  env: index(envs.length - 1),
  // 0 draws a target that does not match what was asked or sampled.
  provider: index(3),
  model: index(3),
  project: index(3),
  // 0 puts the answer at or past the budget. Otherwise it arrives inside it.
  late: index(3),
  elapsedMs: index(FleetPlacement.PLACEMENT_BUDGET_MS - 1),
  sampled: Schema.Array(index(envs.length - 1)),
}, (input) => Effect.sync(() => {
  const here = laptop.environmentId;
  const environment = envs[input.env] as typeof here;
  const target = {
    environmentId: environment,
    projectId: input.project === 0 ? ProjectId.make("project:other") : boxProject,
    providerInstanceId: input.provider === 0 ? ProviderInstanceId.make("other") : modelSelection.instanceId,
    model: input.model === 0 ? "other" : modelSelection.model,
  };
  const kind = kinds[input.kind]!;
  const reply: FleetPlacement.FleetReply | undefined =
    kind === "none" ? undefined
    : kind === "launch" ? { state: "launch", target }
    : kind === "held" || kind === "ran_locally" ? { state: kind, environment }
    : kind === "finished" ? { state: "finished", child: "child" }
    : { state: kind };
  // This machine may even appear among the peers. A launch there must still stay here.
  const peers = input.sampled.map(i => envs[i] as typeof here).map(id => ({ id, project: boxProject, label: id }));
  const elapsedMs = input.late === 0 ? FleetPlacement.PLACEMENT_BUDGET_MS + input.elapsedMs : input.elapsedMs;
  const placed = decideUnderTest({ here, reply, elapsedMs, peers, selection: modelSelection });
  const placeable = kind === "launch" &&
    elapsedMs < FleetPlacement.PLACEMENT_BUDGET_MS &&
    environment !== here &&
    input.provider > 0 && input.model > 0 && input.project > 0 &&
    peers.some(p => p.id === environment);
  expect(placed._tag).toBe(placeable ? "Peer" : "Here");
  if (placed._tag === "Peer") expect(placed.peer.id).toBe(environment);
}), { arbitrary: { runs: Number(process.env.FLEET_PROP_RUNS ?? 500) } });

// The edge of the budget, every run: 4,999 ms may place on a peer and 5,000 ms may not.
it.effect("Fleet decides at the edge of the budget", () => Effect.sync(() => {
  const east = "environment-east" as typeof laptop.environmentId;
  const input = {
    here: laptop.environmentId,
    reply: { state: "launch", target: { environmentId: east, projectId: boxProject,
      providerInstanceId: modelSelection.instanceId, model: modelSelection.model } } as const,
    peers: [{ id: east, project: boxProject, label: "east" }],
    selection: modelSelection,
  };
  expect(decideUnderTest({ ...input, elapsedMs: FleetPlacement.PLACEMENT_BUDGET_MS - 1 })._tag).toBe("Peer");
  expect(decideUnderTest({ ...input, elapsedMs: FleetPlacement.PLACEMENT_BUDGET_MS })._tag).toBe("Here");
}));

// The edge of sampling, every run: a sample done at 1,999 ms is kept, one done at 2,000 ms is not.
it.effect("Fleet keeps a sample only inside the sampling bound", () => Effect.sync(() => {
  expect(FleetPlacement.sampledInTime(10_000, 10_000 + FleetPlacement.SAMPLE_BUDGET_MS - 1)).toBe(true);
  expect(FleetPlacement.sampledInTime(10_000, 10_000 + FleetPlacement.SAMPLE_BUDGET_MS)).toBe(false);
}));
