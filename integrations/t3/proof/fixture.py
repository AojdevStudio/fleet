"""Extend T3's real linked MCP fixture in a disposable checkout."""
import os
import pathlib
import sys

root = pathlib.Path(__file__).parent
source = pathlib.Path(sys.argv[1]) / 'apps/server/src/peer/RemoteDelegation.test.ts'
s = source.read_text()


def replace(before, after, count=1):
    global s
    assert before in s, before
    s = s.replace(before, after, count)


s = '''import { CALM_HOST_PRESSURE, EnvironmentId, OrchestratorMcpCapabilitiesInput, OrchestratorMcpCapabilitiesResult,
  OrchestratorMcpFailure } from "@t3tools/contracts";
import * as Tool from "effect/ai/Tool";
import * as HostResources from "../resourceTelemetry/HostResources.ts";
import * as McpSignIn from "../mcpApps/McpSignIn.ts";
import * as FleetPlacement from "./FleetPlacement.ts";
import * as Schema from "effect/Schema";
import * as Clock from "effect/Clock";
import * as Scope from "effect/Scope";
import * as Fiber from "effect/Fiber";
import * as Scheduler from "effect/Scheduler";
import * as Exit from "effect/Exit";
import * as Duration from "effect/Duration";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { closeSync, constants, mkdtempSync, openSync, readFileSync, renameSync, rmSync, writeFileSync, writeSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
/** Link fields the laptop's parent thread is created with. */
let parentStamp: object = {};
/** What the environment that started the parent answers about the thread there. Unset: its real answer. */
let originThread: object | undefined;
/** Reads of that thread the laptop sent. */
let originReads = 0;
/** How long the laptop's event loop is held as that read answers. */
let originHoldMs = 0;
let failReply = false;
/** The project and workspace strategy of the last launch a peer accepted. */
let lastLaunch: { readonly projectId: unknown; readonly workspaceStrategy: unknown } | undefined;
/** A peer that answers as one on the older patch, with `fleetRevision` and no `fleetCommit`. */
let oldPeer: string | undefined;
/** A peer whose project for this repository is a fork: its `upstream` names another repository. */
let forkPeer: string | undefined;
/** Adds a second project on the fork peer, which has this repository as its canonical key. */
let forkAlsoCanonical = false;
let machineReads = 0;
/** Runs inside each lookup of the laptop's repository. */
let identityHook: Effect.Effect<void> = Effect.void;
// CPU in use on every peer and on the laptop, as a fraction. Each test sets both.
let peerCpu = 0.1;
let laptopCpu = 0.1;
// Injected faults. Each test sets what it needs and the fault clears itself.
/** While set, RemoteDelegation's reads of a parent's Fleet task fail. Counts each one. */
let failFleetTaskReads = false;
let fleetTaskReadFailures = 0;
/** Reads of the laptop's own machine that fail. */
let failLaptopReads = 0;
/** How long the laptop's own read waits, then how long it holds the event loop before it answers. */
const laptopRead = { sleepMs: 0, holdMs: 0 };
/** A peer whose machine read fails. */
let failPeerRead: string | undefined;

const realFetch = globalThis.fetch;
/** Every request of T3's that reached the broker, in order, as the proxy in front of it logged it on arrival. */
const brokerRequests = () => readFileSync(process.env.FLEET_REQUEST_LOG!, "utf8").split("\\n").filter(Boolean)
  .map(line => { const [op, key] = line.split(" "); return { op: op!, key: key! }; });
/** Reads of this parent's links that fail. */
let failLinks = 0;
/** How long each peer takes to read its machine, and one peer that takes longer. */
let peerDelayMs = 0;
const slowPeers = new Map<string, number>();
/** How long the laptop's read of its links waits, then how long it holds the event loop. */
const linksRead = { sleepMs: 0, holdMs: 0 };
/** Calls the laptop makes to its peers' tools. */
let peerCalls = 0;
/** Run just before and just after the laptop records a task placed on a peer. */
let beforeRemoteRecord: Effect.Effect<void> = Effect.void;
let afterRemoteRecord: Effect.Effect<void> = Effect.void;
/** Run on the calling fiber just before the laptop records an ordinary local task. */
let beforeLocalAccept: Effect.Effect<void> = Effect.void;
/** Runs as each peer reads its machine, during the laptop's sampling. */
let onPeerRead = () => {};
/** Ordinary local accepts held back, and for how long. */
const slowAccept = { remaining: 0, ms: 0, started: () => {} };
/** Ordinary local accepts that fail. */
let failAccepts = 0;
const readings = (cpuUtilization: number) => ({ sampledAt: Date.now(), cpuUtilization, cpuCount:8,
  availableMemoryBytes:12e9, totalMemoryBytes:16e9, diskFreeBytes:100e9, diskTotalBytes:200e9 });
''' + s
replace("""  beforeFollow: Effect.Effect<void, Orchestrator.OrchestratorV2Error> = Effect.void,
""", """  beforeFollow: Effect.Effect<void, Orchestrator.OrchestratorV2Error> = Effect.void,
  /** A fixed home, so a restart keeps the laptop's state directory. */
  home?: string,
""")
replace('{ prefix: "t3-remote-delegation-laptop-" }', 'home ?? { prefix: "t3-remote-delegation-laptop-" }')
# The laptop reads its own machine through the same service as a peer.
replace("""        RemoteDelegation.layer.pipe(
""", """        RemoteDelegation.layer.pipe(
          Layer.provide(Layer.mock(HostResources.HostResources)({
            read: Effect.suspend(() => failLaptopReads > 0
              // The read has no error channel, so its failure is a defect.
              ? (failLaptopReads--, Effect.die(new Error("Injected machine read failure.")))
              : laptopRead.sleepMs + laptopRead.holdMs === 0 ? Effect.succeed(readings(laptopCpu))
              : Effect.sleep(laptopRead.sleepMs).pipe(Effect.andThen(Effect.sync(() => {
                  const until = performance.now() + laptopRead.holdMs;
                  while (performance.now() < until);
                  return readings(laptopCpu);
                })))),
            readPressure: Effect.succeed(CALM_HOST_PRESSURE),
          })),
""")
# laptop: RemoteDelegation's read of a parent's Fleet task can fail
replace("""                  getThreadEventSequence: (threadId: ThreadId) =>""", """                  getThreadRecords: ((threadId, kinds, options) =>
                    failFleetTaskReads && options?.subagentIds?.some((id) => id.includes("fleet"))
                      ? Effect.suspend(() => { fleetTaskReadFailures++;
                          return Effect.fail(new OrchestratorMcpFailure({code:"orchestration_error",message:"Injected task read failure."})); })
                      : threads.getThreadRecords(threadId, kinds, options)) as typeof threads.getThreadRecords,
                  getThreadEventSequence: (threadId: ThreadId) =>""")
# laptop: an ordinary local accept can be held back
replace("""      Layer.provideMerge(layerThreads),
""", """      Layer.provide(Layer.effect(ThreadManagement.ThreadManagementService,
        Effect.map(ThreadManagement.ThreadManagementService, real => ({ ...real,
          dispatch: (command: Parameters<typeof real.dispatch>[0]) =>
            command.type === "delegated_task.request" && failAccepts > 0
              ? Effect.suspend(() => { failAccepts--;
                  return Effect.fail(new ThreadManagement.ThreadManagementProviderInstanceDisabledError({
                    projectId: ProjectId.make("project:laptop"), instanceId })); })
            : command.type === "delegated_task.request" && slowAccept.remaining > 0
              ? Effect.suspend(() => { slowAccept.remaining--; slowAccept.started();
                  return Effect.sleep(slowAccept.ms).pipe(Effect.andThen(real.dispatch(command))); })
            : command.type === "delegated_task.request"
              ? Effect.suspend(() => beforeLocalAccept).pipe(Effect.andThen(real.dispatch(command)))
            : command.type === "delegated_task.remote.request"
              ? Effect.suspend(() => beforeRemoteRecord).pipe(Effect.andThen(real.dispatch(command)),
                  Effect.tap(() => Effect.suspend(() => afterRemoteRecord)))
              : real.dispatch(command) }))).pipe(Layer.provide(layerThreads))),
      Layer.provideMerge(layerThreads),
""")
replace("""      threads: Context.get(here, ThreadManagement.ThreadManagementService),
""", """      threads: Context.get(here, ThreadManagement.ThreadManagementService),
      settings: Context.get(here, ServerSettings.ServerSettingsService),
""")
# The laptop can run an ordinary local delegate with the parent's model, or with gpt-5.5.
replace("""      Layer.provide(McpToolkitSupport.layerMcpToolkitSupport),
""", """      Layer.provide(ProviderRegistryMock.layer([{...boxClaude, instanceId, driver,
        models:[{...boxClaude.models[0]!, slug:modelSelection.model}, {...boxClaude.models[0]!, slug:"gpt-5.5"}]}])),
      Layer.provide(ProviderAdapterRegistry.layerFromAdapters([adapter])),
      Layer.provide(McpToolkitSupport.layerMcpToolkitSupport),
""")
replace('"/home/me/app"', 'process.env.FLEET_FIXTURE!', -1)
replace('"/srv/app"', 'process.env.FLEET_PEER!')
replace('const boxToolkitLayer = (thread: BoxThread, options?: BoxOptions) => {', """
const boxToolkitLayer = (thread: BoxThread, options?: BoxOptions, id?:string) => {
  const fork = { canonicalKey: "github.com/upstream/app", locator: { source: "git-remote" as const, remoteName: "upstream",
    remoteUrl: "git@github.com:upstream/app.git" }, origin: { canonicalKey: "github.com/acme/app", remoteUrl: "git@github.com:acme/app.git" } };
  const forked = forkPeer !== undefined && id === forkPeer;
  const registered = boxProjects.map(p => p.id===boxProject && id==="environment-west"
    ? {...p, workspaceRoot:process.env.FLEET_WEST!}
    : p.id===boxProject && forked && !forkAlsoCanonical ? {...p, repositoryIdentity: fork} : p)
    .concat(forked && forkAlsoCanonical
      ? [{...boxProjects.at(-1)!, id: ProjectId.make("project:box-fork"), title: "fork", repositoryIdentity: fork}] : []);
""")
replace('''      ? boxProjects
      : boxProjects.map((project) =>''', '''      ? registered
      : registered.map((project) =>''')
# A later run must never replace the launch run during recovery.
replace('...liveThreadShell(threadId, { runtimeMode: "full-access" }),',
        '...liveThreadShell(threadId, { runtimeMode: "full-access" }), latestRunId: boxLaterRunId,')
replace('runOf(status),',
        '{...runOf(status), userMessageId: MessageId.make(threadId)},')
replace('ProviderRegistryMock.layer([boxClaude])', '''
  ProviderRegistryMock.layer([boxClaude, {...boxClaude, instanceId, driver,
    models:[{...boxClaude.models[0]!,slug:modelSelection.model}]}])''')
replace('layerFromAdapters([boxClaudeAdapter])',
        'layerFromAdapters([boxClaudeAdapter, {...boxClaudeAdapter, instanceId, driver}])')
replace('? laptopRepoIdentity : null),', '? laptopRepoIdentity : null).pipe(Effect.tap(() => identityHook)),')
replace('    McpHttpServer.layerProjectRegistration,', '''
    McpHttpServer.layerProjectRegistration,
    (McpHttpServer.layerEnvironmentToolkit ?? Layer.empty).pipe(
      Layer.provide(Layer.mock(McpSignIn.McpSignIn)({})),
      Layer.provide(Layer.mock(HostResources.HostResources)({
        read: Effect.suspend(() => {
          machineReads++;
          onPeerRead();
          const reading = readings(peerCpu);
          const delay = (id === undefined ? undefined : slowPeers.get(id)) ?? peerDelayMs;
          return delay > 0 ? Effect.sleep(delay).pipe(Effect.as(reading)) : Effect.succeed(reading);
        }),
        readPressure: Effect.succeed(CALM_HOST_PRESSURE),
      })),
    ),''')
# Only inject a lost response after the real peer accepts the launch.
replace('Layer.provideMerge(PeerForwarding.layer),', '''
  Layer.provideMerge(Layer.effect(PeerForwarding.PeerForwarding, Effect.gen(function* () {
    const real = yield* PeerForwarding.PeerForwarding;
    return PeerForwarding.PeerForwarding.of({...real,
      links: (scope) => failLinks > 0
        ? Effect.suspend(() => { failLinks--;
            return Effect.fail(new OrchestratorMcpFailure({code:"orchestration_error",message:"Injected link read failure."})); })
        : linksRead.sleepMs + linksRead.holdMs === 0 ? real.links(scope)
        : Effect.sleep(linksRead.sleepMs).pipe(Effect.andThen(real.links(scope)), Effect.tap(() => Effect.sync(() => {
            const until = performance.now() + linksRead.holdMs;
            while (performance.now() < until);
          }))),
      call: (scope,tool,id,args) => (peerCalls++, failPeerRead === id && tool.name === "t3_environment_read")
        ? Effect.fail(new OrchestratorMcpFailure({code:"orchestration_error",message:"Injected peer read failure."}))
        :
      real.call(scope,tool,id,args).pipe(Effect.map(reply => {
        if (tool.name === "t3_thread_read" && originThread !== undefined) {
          originReads++;
          const until = performance.now() + originHoldMs;
          while (performance.now() < until);
          const read = reply as { thread: object };
          return { ...read, thread: { ...read.thread, ...originThread } } as unknown as typeof reply;
        }
        if (oldPeer !== id || tool.name !== "t3_fleet_inspect") return reply;
        // Its answer names the commit as the older patch did. An older parent places on it.
        const { fleetCommit, ...rest } = reply as { fleetCommit?: string };
        return (fleetCommit === undefined ? reply : { ...rest, fleetRevision: fleetCommit }) as typeof reply;
      }), Effect.tap(() => {
        if (!failReply || tool.name!=="t3_fleet_launch") return Effect.void;
        failReply=false;
        return Effect.fail(new OrchestratorMcpFailure({code:"orchestration_error",message:"Lost launch response."}));
      }))
    });
  })).pipe(Layer.provide(PeerForwarding.layer))),''')
replace("const makeLaptop = (", "const makeLaptopBase = (")
replace("      remote: Context.get(here, RemoteDelegation.RemoteDelegation),\n",
        "      remote: Context.get(here, RemoteDelegation.RemoteDelegation),\n      forwarding: Context.get(here, PeerForwarding.PeerForwarding),\n")
replace("Ref.get(thread.runless).pipe(",
        "(lastLaunch = {projectId: input.projectId, workspaceStrategy: input.workspaceStrategy}, Ref.get(thread.runless)).pipe(")
replace('      commandId: CommandId.make("command:create:laptop-parent"),\n',
        '      ...parentStamp,\n      commandId: CommandId.make("command:create:laptop-parent"),\n')
cases = (root / 'placement.inc').read_text() + (root / 'commit.inc').read_text() + (root / 'linked.inc').read_text() + (root / 'hint.inc').read_text() + (root / 'decide.inc').read_text()
# Planted mutants of the decision, one per condition, which the property must catch.
launched = 'input.reply?.state === "launch" ? input.reply.target : undefined'
mutant = {
    "budget": "elapsedMs: 0",
    "here": 'here: "environment-nowhere" as typeof input.here',
    "provider": f"selection: {{...input.selection, instanceId: ({launched})?.providerInstanceId ?? input.selection.instanceId}}",
    "model": f"selection: {{...input.selection, model: ({launched})?.model ?? input.selection.model}}",
    "peer": f"peers: [...input.peers, ...(({launched}) ? [{{id: ({launched})!.environmentId, project: ({launched})!.projectId, label: \"planted\"}}] : [])]",
}.get(os.getenv("FLEET_PLANT_DECIDE", ""))
if mutant:
    cases = cases.replace("const decideUnderTest = FleetPlacement.decide;",
        "const decideUnderTest: typeof FleetPlacement.decide = input => FleetPlacement.decide({...input, " + mutant + "});")
if os.getenv("FLEET_WITHDRAW"):
    cases += (root / 'withdraw.inc').read_text()
if os.getenv("FLEET_HOLDOUT"):
    for old, new in [('"research"', '"review"'), ('==="environment-east"', '==="environment-west"'),
                     ('Ref.set(first.', 'Ref.set(placeholder.'), ('Ref.set(second.', 'Ref.set(first.'),
                     ('Ref.set(placeholder.', 'Ref.set(second.'), ('Deferred.succeed(first.finished', 'Deferred.succeed(placeholder.finished'),
                     ('Deferred.succeed(second.finished', 'Deferred.succeed(first.finished'),
                     ('Deferred.succeed(placeholder.finished', 'Deferred.succeed(second.finished'), ('toBe("east")', 'toBe("west")')]:
        cases = cases.replace(old, new)
if os.getenv("FLEET_NO_RESTART"):
    cases = cases.replace('const {ids, free, remaining} = yield* Effect.scoped(Effect.gen(function* () {', 'const {ids, free, remaining, after} = yield* Effect.gen(function* () {').replace('return {ids,free,', 'return {ids,after:a,free,').replace('    }));\n    yield* Ref.set', '    });\n    yield* Ref.set').replace('    const after = yield* makeLaptop(db,offers,linking);', '')
marker = '// Generated by Fleet in a disposable T3 checkout.\n'


def generate(output, text):
    if output.exists() and not output.read_text().startswith(marker):
        sys.exit(f"Refusing to overwrite {output}")
    output.write_text(marker + text)


generate(source.with_name('FleetProof.test.ts'), s + cases)
# The peer's own launch of a placed child, with T3's real worktree code on a real repository.
launches = pathlib.Path(sys.argv[1]) / 'apps/server/src/orchestration-v2/ThreadLaunchService.test.ts'
generate(launches.with_name('FleetLaunchProof.test.ts'), launches.read_text() + (root / 'launch.inc').read_text())
