# Automatic placement for T3 delegates

T3 owns the queue, thread, cancellation, result and parent wake. Fleet chooses
one machine and holds one slot. The agent uses its normal tool.

```json
{"task":"Read the repository and explain how retries work.","role":"research","clientRequestId":"retry-review-1"}
```

This is a source patch for an isolated experiment. It does nothing to installed
T3 servers. It targets [T3 at 96c6ba20](https://github.com/pingdotgg/t3code/tree/96c6ba208955336e6b230b75474db45d8db8ac05).
The upstream MIT notice is in [LICENSE](LICENSE).

## What happens on a call

1. A patched T3 parent checks the caller, project and local Git state. A shared
   research or review request on a clean, allowed repository enters T3's event
   log. T3 returns a task ID. The usual wait mode still waits. Repeat the same
   request ID in the same caller namespace to recover the task.
2. In the background, T3 reads up to four reachable full-access links at once.
   It checks the repository key, exact clean commit, provider instance, model,
   runtime mode, active thread count, disk, CPU, available memory and pressure.
   A burst from the same parent can share a read for 500 ms. Each task requests
   its own reservation. The task text stays in T3.
3. Fleet checks freshness, project permissions, protected resources and existing
   holds in one SQLite transaction. It ranks the slots left on each machine
   under its shared physical machine limit. It uses guest readings for a VM.
   It does not resize guests or measure other guests through the hypervisor.
4. When no peer qualifies, T3 waits. A local release wakes waiters. Other
   changes are picked up on a five-second retry, plus measurement time.
   There is no FIFO guarantee. Only linked peers compete. A clean commit that
   exists only locally may wait indefinitely. Cancel it in T3 to end the wait.
5. T3 checks the parent again, then the selected T3 peer checks Git again and
   invokes its own thread launch handler. T3 follows the run and delivers the
   result. Fleet frees the slot after terminal evidence. A visible thread can
   count both as active and as reserved, which can leave some capacity idle.

An explicit environment or project, a driver selection, worktree isolation,
other roles, a linked parent, tool overrides, a dirty or unreadable checkout
and projects outside the allowlist keep T3's normal path. Composer drafts,
schedules, native subagents, direct launches and commands run by children
bypass this integration. The research and review roles indicate intent.
They do not make a shared checkout immutable or restrict filesystem writes.
The revision check is a point-in-time check. There is no checkout lock.

## Isolated verification

Start at the Fleet repository root. Use an empty scratch directory and the
toolchain pinned by T3. The proof creates its own disposable configuration,
loopback servers, Git copies and SQLite state. It writes one generated test
inside the disposable checkout. It does not require a provider account.

```sh
export T3_SOURCE="$(mktemp -d)/t3"
git clone --depth 1 --branch v0.1.17-nightly.20261213.6158 https://github.com/pingdotgg/t3code.git "$T3_SOURCE"
git -C "$T3_SOURCE" apply --check "$PWD/integrations/t3/automatic.patch"
git -C "$T3_SOURCE" apply "$PWD/integrations/t3/automatic.patch"
(cd "$T3_SOURCE" && pnpm --filter 't3...' --filter @t3tools/scripts --filter @t3tools/oxlint-plugin-t3code --filter . install --frozen-lockfile --ignore-scripts)
cargo build -p fleet-sched
sh integrations/t3/verify.sh
```

The full Fleet verify loop also runs this proof when T3_SOURCE is set.
Without it, CI parses the patch and Python scripts and runs the Rust tests
and sequence models. It does not fetch or compile another repository.

The proof uses T3's real v2 parent, in-memory SQLite projections, authenticated
loopback MCP links, project and launch handlers and the Rust HTTP broker.
The peers use T3's test doubles for machine readings, project and provider
data, active thread lists and child execution. Each has a separate Git copy.
The restart rebuilds the parent services over the same database. It does
not simulate a power cut or run a model.

On the pinned unmodified source, the explicit target control passed and both
automatic tests failed. The patch passed both. Two one-slot peers took one
child each. The third waited and started on the released peer without another
agent call. The runner also reverses the release order with review tasks,
keeps the parent alive, and drops one accepted launch response. It checks
three distinct terminal child IDs in Fleet. Queue cancellation, parent Stop
and duplicate submission use T3's normal interfaces. Two more runs cancel a
running task twice before a parent restart and inject HTTP 503 on the first
return of an unused permit. The checks require the waiting child to start
after the cancelled run ends and the unused permit to reach the ledger.

Ten local three-request bursts on 2026-12-13 took a median 22.2 ms to return
all three task IDs and 82.8 ms to reach both simulated launches from submission.
The slowest observations were 27.9 and 100.4 ms. Each burst read each machine
once. These times exclude real networking, inference and large working trees.
They measure the whole local path, not the incremental cost over native T3.

## Configuration and recovery

For an isolated integration, patch the parent and every participating peer.
Use [one broker with thread limits](../../docs/T3-THREADS.md) and configure
the parent before starting it. Use comma-separated canonical repository keys.

```sh
export T3_FLEET_PROJECTS=github.com/acme/app
export T3_FLEET_SERVER=http://127.0.0.1:7000
export T3_FLEET_TOKEN_FILE=/path/to/private/token
```

Use HTTPS off loopback. Both ends need synchronized clocks. Zero limits keep
a machine in inventory without granting it work. Set trial limits separately
from worker budgets. No automatic balancing occurs without the allowlist.

Read T3's `task_status` and use its `placementKey` with the Fleet client to
see the last recorded inputs, holds and exclusions. Before the first reserve
there is no Fleet record. Missing peer reads produce no sample.

```sh
echo '{"op":"status","key":"<placementKey>"}' | fleet thread
```

On restart T3 scans open tasks. A held key cannot authorize another launch.
T3 looks up the original launch by the peer's request namespace and initial
message. An unconfirmed launch keeps its slot for investigation. A cancellation
or crash during an uncertain send may need manual reconciliation. Check T3
on the named machine before taking any action. A timeout never proves that
nothing ran. Only a trusted caller with proof of no start may return a permit
using `not_started`. T3 retries a temporary refusal in the same follower.
If that process dies during withdrawal, the operator must reconcile the hold.
Fleet cannot verify that attestation independently.

T3 gives a normal release 250 ms before returning the result and retrying
the pending release separately. If the link fails permanently, inspect the
held key. No timer frees ambiguous holds. The bounded [model](../../.agents/skills/verify-fleet-scheduler/model/AutomaticDispatch.tla)
checks a single launch, retention while live and progress or a visible
exception under fair retries. It does not prove all network interleavings.

To roll back, stop new submissions, drain or cancel pending T3 tasks and
reconcile holds first. Clear the allowlist and restart the isolated parent.
Keep the broker data and a version that understands withdrawn keys. The old
broker would count withdrawn permits as held. Discard the disposable checkout
only after the experiment ends. Production services remain unchanged.
