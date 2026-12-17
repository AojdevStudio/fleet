
// The launch a peer makes for a placed child, on a real Git repository, with the request
// RemoteDelegation sends: a new worktree at the parent's commit, on a named branch.
const fleetBranch = "fleet-" + "a".repeat(64);
const fleetLaunch = (asked: string) => ({
  ...launchInput({
    command: "command:fleet-launch",
    thread: "thread:fleet-child",
    message: "Read the repository and summarize it.",
    workspace: { type: "worktree", baseRef: asked, branch: fleetBranch, startFromOrigin: false } as const,
  }),
  createdBy: "agent" as const,
  creationSource: "mcp" as const,
  linkOrigin: { sessionId: "mcp-session:laptop", label: "Laptop", access: "full-access" as const },
});
/** The repository's root moves to its own commit on another branch and gets an untracked file. */
const moveRoot = (repo: string, git: GitVcsDriver.GitVcsDriver["Service"]) =>
  Effect.gen(function* () {
    const run = (args: string[]) =>
      git.execute({ operation: "fleet-proof", cwd: repo, args }).pipe(Effect.map((r) => r.stdout.trim()));
    const asked = yield* run(["rev-parse", "HEAD"]);
    yield* run(["switch", "-q", "-c", "elsewhere"]);
    yield* run(["commit", "-q", "--allow-empty", "-m", "elsewhere"]);
    yield* (yield* FileSystem.FileSystem).writeFileString(`${repo}/dirty.txt`, "x");
    const root = () =>
      Effect.all([run(["rev-parse", "HEAD"]), run(["branch", "--show-current"]), run(["status", "--porcelain"])]);
    return { run, asked, root, before: yield* root() };
  });

it.live("Fleet launches a placed child in a new worktree at the parent's commit and leaves a dirty root alone", () =>
  withGitRepo("fleet-launch-", ({ repo, git }) =>
    Effect.gen(function* () {
      const { asked, root, before } = yield* moveRoot(repo, git);
      let named = 0;
      const fixture = makeLaunchFixture({
        workspaceRoot: repo,
        generateBranchName: () => Effect.sync(() => (named++, { branch: "generated-branch" })),
      });
      yield* Effect.gen(function* () {
        const launches = yield* ThreadLaunch.ThreadLaunchService;
        const launched = yield* launches.launch(fleetLaunch(asked));
        const projection = yield* preparationSettled(launched.threadId);
        assert.equal(projection.runs[0]?.status, "starting");
        const folder = projection.thread.worktreePath!;
        assert.notEqual(folder, repo);
        const inFolder = (args: string[]) =>
          git.execute({ operation: "fleet-proof", cwd: folder, args }).pipe(Effect.map((r) => r.stdout.trim()));
        assert.equal(yield* inFolder(["rev-parse", "HEAD"]), asked);
        assert.equal(yield* inFolder(["branch", "--show-current"]), fleetBranch);
        assert.equal(yield* inFolder(["status", "--porcelain"]), "");
        assert.deepEqual(yield* root(), before);
        assert.equal(named, 0);
      }).pipe(Effect.provide(fixture.layer));
    }),
  ),
);

// A setup that fails after T3 recorded the worktree fails the run and keeps the folder for cleanup.
it.live("Fleet fails a placed child's run when its worktree setup fails, and leaves the dirty root alone", () =>
  withGitRepo("fleet-launch-setup-", ({ repo, git }) =>
    Effect.gen(function* () {
      const { asked, root, before } = yield* moveRoot(repo, git);
      const fixture = makeLaunchFixture({
        workspaceRoot: repo,
        runSetup: (input) =>
          Effect.succeed({
            status: "started" as const,
            scriptId: "setup",
            scriptName: "Setup",
            scriptCommand: "exit 1",
            terminalId: "terminal:setup",
            cwd: input.worktreePath,
            async: false,
            completion: Effect.succeed({ exitCode: 1, durationMs: 1 }),
          }),
      });
      yield* Effect.gen(function* () {
        const launches = yield* ThreadLaunch.ThreadLaunchService;
        const launched = yield* launches.launch(fleetLaunch(asked));
        const projection = yield* preparationSettled(launched.threadId);
        assert.equal(projection.runs[0]?.status, "failed");
        assert.notEqual(projection.thread.worktreePath, null);
        assert.include(yield* git.listLocalBranchNames(repo), fleetBranch);
        assert.equal(fixture.setupCalls.length, 1);
        assert.deepEqual(yield* root(), before);
      }).pipe(Effect.provide(fixture.layer));
    }),
  ),
);
