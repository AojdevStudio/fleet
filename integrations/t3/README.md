# Automatic placement for T3 delegates

T3 owns the queue, thread, cancellation, result and parent wake. Fleet chooses
one machine and holds one slot. The agent uses its normal tool.

```json
{"task":"Read the repository and explain how retries work.","role":"research","clientRequestId":"retry-review-1"}
```

This is a source patch for an isolated experiment. It does nothing to installed
T3 servers. It targets [T3 at 5af8b66e](https://github.com/pingdotgg/t3code/tree/5af8b66ed9dac8aebff33296b86fed2af09971b7).
The upstream MIT notice is in [LICENSE](LICENSE).

## What happens on a call

1. A patched T3 parent checks the caller, project and local Git state. Only a
   shared research or review request on a clean, allowed repository goes on.
   The parent-active check here is the one the previous patch used. It already
   differed from native delegation, which also accepts a background run.
   Calls with the same request ID take turns until the first one's task is
   recorded. Each first reads the parent's tasks for that request, here or on
   a peer, and returns the one it finds. A failed read fails the call. It is
   never taken as "no task". As on main, a retry after its repository left the
   allowlist takes the native path, so this promise covers placement only
   while the repository stays allowed.
2. T3 decides once where the delegate runs, before one 5 second deadline
   (`PLACEMENT_BUDGET_MS`). The deadline starts after the checks in step 1,
   which include the repository identity and a clean-checkout check of up to 3
   seconds. Reading the links and every sample, this machine's included, get at
   most its first 2 seconds (`SAMPLE_BUDGET_MS`). A link list or a sample counts
   only if its read finished before those 2 seconds, checked on the clock when
   it finishes, and a late link list starts no peer read. Reading the Fleet
   token and the reservation get what is left of the 5. T3 measures both on the
   monotonic clock, so a step of the wall clock neither lengthens nor shortens
   them. It reads up to four reachable full-access links at once and this
   machine at the same time. For each it gets the repository key, whether the
   peer's repository holds the parent's commit, provider instance, model,
   runtime mode, active thread count, disk, CPU, available memory and pressure. This machine's readings go through the
   same conversion as a peer's. Its eligibility comes from the checks an
   ordinary local delegate runs, including the project's provider switch. If this machine's
   own read fails or times out, the delegate stays here and no reservation is
   sent. A peer whose read fails or misses the 2 seconds is only left out, and
   the others still compete. The task text stays in T3.
3. T3 sends one reservation with `local` set to this machine. Fleet checks
   freshness, project permissions, protected resources and existing holds in
   one SQLite transaction. It ranks the slots left on each machine under its
   shared physical machine limit. It uses guest readings for a VM. It does not
   resize guests or measure other guests through the hypervisor.
4. If Fleet grants a peer, T3 records the task with that grant and returns its
   ID. Repeat the same request ID in the same caller namespace to recover it.
   The selected peer checks again that its repository holds the commit and
   invokes its own thread launch handler. The child runs in a new worktree at
   that commit, on a branch named `fleet-<key>`, so the peer makes no
   branch-name model call. See [What a peer needs](#what-a-peer-needs).
   T3 follows the run and delivers the result. Fleet frees the slot after
   terminal evidence. A visible thread can count both as active and as
   reserved, which can leave some capacity idle.
5. In every other case the delegate runs here through T3's ordinary local path,
   the same code as with placement off, and carries no Fleet state. That covers
   Fleet picking this machine, no machine qualifying, an unexpected reply, a
   refusal, an error, and a broker that is down or slower than the deadline.
   When every machine is full, the delegate runs here at once, as it does
   without placement. There is no admission control.

`ran_locally` in Fleet's record means Fleet left the request to the parent's
own machine and holds nothing for it. Fleet does not know whether a child
started there. When the broker was never reached, or refused the request,
Fleet has no record of the decision at all.

A task never changes where it runs after it is decided. Staying here only
returns to T3's ordinary path. T3 sends Fleet nothing more for that decision,
in the foreground or later. A later call with the same request ID decides
again and can send its own reserve.

The deadline bounds the decision's waits on peers, on the broker and on this
machine's own reads. A peer that writes its own session renewal before it
answers is part of that wait. The deadline does not bound T3's one database
writer. Each peer read writes what it learns about its link (when it was last
reached, its last error, a renewed expiry, a new label) as it learns it, as
every peer call on main does. A write that has begun finishes, and the
delegate's own task record is written after it. In the proof, a link update
that held the writer for about 7 seconds made the delegate start here, once,
with no Fleet state, 7949 ms after the call in the run at `edf7e47`. So a
delegate with placement on waits at most the 5 second decision, plus any link
write already under way in T3's own database.

Deciding once also has a cost. In five ways a slot stays held at Fleet with
no child until its hold lifetime (`hold_ttl_ms`, default 30 minutes) expires:

- Fleet grants a peer and T3 never sees the reply, or sees a `launch` it
  cannot use (it came after the deadline, or names a machine, provider or
  model T3 did not ask for). The delegate runs here.
- T3 hears a usable `launch` but cannot record the Fleet task. The call fails
  with "Unable to persist this delegation." This one is new: main recorded
  the task before it asked Fleet.
- The launch handshake with the peer fails before the launch is sent, and the
  link then recovers. The follower reserves again, reads `held`, finds no
  earlier launch on the peer and fails the task with the slot still held.
  Main does the same.
- The parent restarts after a usable grant and before the Fleet task is
  recorded. Nothing holds the grant any more.
- The parent restarts between recording a Fleet task and launching it. The
  slot stays held for investigation, as before.

Each costs one slot of placement capacity, never a second child. A grant that
a cancelled task never launched goes back on its own with `not_started`. See
[Lost slots](#lost-slots). Two later failures hold nothing. A peer that no
longer holds the commit at launch refuses it, and the follower returns the slot
with `not_started` and fails the task with "The requested checkout changed
before launch." A child whose worktree setup fails ends as a failed child, and
Fleet finishes its slot.

An explicit environment or project, a driver selection, worktree isolation,
other roles, a linked parent that does not qualify (see
[Parents started from another machine](#parents-started-from-another-machine)),
tool overrides, a dirty or unreadable checkout,
projects outside the allowlist and a request ID the ordinary path already took
keep T3's normal path. Composer drafts,
schedules, native subagents, direct launches and commands run by children
bypass this integration. The research and review roles indicate intent.
They do not make a shared checkout immutable or restrict filesystem writes.
The revision check is a point-in-time check. There is no checkout lock.

## Parents started from another machine

A thread that an agent on another machine launched here over a link is a linked
parent. Its delegates are placed only when all of these are true:

- The link has full access.
- The thread is top level here. It is not a subagent, a fork, a workflow step
  or a task placed here from another machine.
- A person started the thread that launched it. This machine asks the other
  environment, over its own link to it, with T3's ordinary `t3_thread_read`.
  That thread must be top level there too, and no other thread may have
  delegated it. A thread launched with no message does not record who launched it,
  so it does not qualify, whoever writes to it later. The launching
  thread can complete an empty launch by retrying with a message, the same request
  ID, the same caller namespace and the same link session. Another thread cannot
  complete that launch.

This machine needs its own link to the environment that started the thread. Any
access level works, because the check only reads. The other environment needs no
patch, so a stock desktop app can be the one that starts the work.

This machine takes the launcher's name only from the message that T3's own launch
wrote, never from one a client or another agent sent. It then asks that environment
itself, so the launch request and its agent can't claim the answer. A machine linked
with full access is trusted to name its own thread, as it already is for everything
else such a link may do here. When a person did not start that thread, or the read fails or
takes more than 2 seconds (`ORIGIN_BUDGET_MS`), the delegate stays here and
nothing is sent to Fleet. The 2 seconds come before the 5 second decision, so
these two budgets add up to 7 seconds for a linked parent. The checkout check, the wait
for an earlier call with the same request ID, and a database write already under way
come on top, as they do for any parent. A retry finds its placed task before the
check, so a failed check never starts a second child.

A placed child still never places. It names the parent that delegated it, and an
agent's thread does not count as a person's. One more limit is on purpose: a
person's thread that launches a thread here, which launches another one on a third
machine, stops there. The third machine sees an agent's thread and keeps the work.

A thread that a person opens on this machine from another device is not a linked
parent. It places as before.

The person can ask in plain words, such as "Have another machine review this
code and tell me what it found." With placement on for the thread's project,
`t3_environment_links` tells the agent to leave the machine, the project
and `isolation` out of `delegate_task` and to set `anotherMachine`, so Fleet
chooses among the other machines only. Their limits still hold. When none has
room, the child runs here. Without that hint an
agent follows T3's general advice, picks a linked machine itself, and Fleet is
never asked. The finished task says where the child ran: `remoteChild` names the
other machine, and a `childThreadId` means it ran here. The agent tells the
person which.

## What a peer needs

A peer qualifies when its repository holds the parent's commit. Its own
checkout can be on any branch, clean or dirty. It needs:

- A T3 project for the repository: one project whose canonical key is the
  repository's, or, when none matches, one project whose `origin` is the
  repository, as on a fork whose `upstream` names another repository. A
  canonical match wins.
- A primary remote that serves the commit by hash without asking for
  credentials. The peer's fetch runs with Git's prompts turned off.
- The patched T3. A peer on the older patch never qualifies for a parent on
  this one. Patch the parent and every peer.

When the inspect of a parent whose link is not read-only finds the commit
missing, the peer starts one fetch of that commit from its primary remote.
Nothing waits for it, and that decision leaves the peer out. So a delegate
whose commit the peer does not hold yet stays here, and the peer fetches the
commit. A later delegate from the same commit can be placed there. The fetch
adds objects only and moves no ref. A read-only caller's inspect starts no
fetch.

The costs:

- Each child placed on a peer gets a new worktree and a new branch there. The
  launch does not remove them. The peer's own storage cleanup settings remove
  a finished worktree folder, and that removal keeps the branch.
- The peer runs the project's setup script in that worktree, as it does for
  any worktree thread a full-access link starts.
- A worktree whose setup fails fails the delegate. It never falls back to
  this machine. The folder stays for the peer's cleanup.
- A parent on an unpushed commit costs a peer one failed fetch each time the
  parent samples it for that commit. The delegate stays here.
- An inspect call from a parent whose link is not read-only can start a
  network fetch on the peer.

## Isolated verification

This checks placement alone. For both patches and the native update tests,
use [the nightly builder](#nightly-updates-for-participating-t3-servers).
Start at the Fleet repository root. Use an empty scratch directory and the
toolchain pinned by T3. The proof creates its own disposable configuration,
loopback servers, Git copies and SQLite state. It writes one generated test
inside the disposable checkout for each of two T3 test files. It does not
require a provider account.

```sh
export T3_SOURCE="$(mktemp -d)/t3"
git init -q "$T3_SOURCE"
commit=$(python3 -c 'import json; print(json.load(open("integrations/t3/release.json"))["commit"])')
git -C "$T3_SOURCE" fetch -q --depth 1 https://github.com/pingdotgg/t3code.git "$commit"
git -C "$T3_SOURCE" checkout -q FETCH_HEAD
git -C "$T3_SOURCE" apply --check "$PWD/integrations/t3/automatic.patch"
git -C "$T3_SOURCE" apply "$PWD/integrations/t3/automatic.patch"
(cd "$T3_SOURCE" && pnpm --filter 't3...' --filter @t3tools/scripts --filter @t3tools/oxlint-plugin-t3code --filter . install --frozen-lockfile --ignore-scripts)
cargo build -p fleet-sched
sh integrations/t3/verify.sh
```

The full Fleet verify loop also runs this proof when T3_SOURCE is set.
Without it, CI runs the offline update tests, checks the patch and Python syntax, and runs the Rust tests
and sequence models. It does not fetch or compile another repository.

The proof uses T3's real v2 parent, in-memory SQLite projections, authenticated
loopback MCP links, project and launch handlers and the Rust HTTP broker.
The peers and this machine use T3's test doubles for machine readings, project
and provider data, active thread lists and child execution. Each peer has a
separate Git clone of one shared bare remote, so a commit the parent has not
pushed is one no peer can fetch. Two more cases run T3's real launch on a real
repository. A restart rebuilds the parent services over the same
database and state directory. It does not simulate a power cut or run a model.

On the patch before this design, 18 of the first 19 cases failed, because the
delegate was recorded as a Fleet task and waited. Each case added since failed
on the code before its fix, with these exceptions. The two interrupt cases
passed there, and only a planted interrupt failed them. The case for the
board's facts about a lost grant, and the check at 4,999 and 5,000 ms, state
what the code already did. With this patch:

- A parent one unpushed commit ahead of both peers starts its child here at
  once. Its record matches an ordinary delegate, and cancel, parent Stop and a
  restart end it as they end the ordinary control.
- A peer whose checkout is on another branch with an untracked file is placed
  on, and it is asked for a new worktree at the parent's commit on the branch
  `fleet-<key>`, with `startFromOrigin` false.
- With a pushed commit the peer lacks, the first delegate stays here and the
  peer fetches the commit once. Its `HEAD` stays where it was and no ref
  contains the commit. The next delegate from that commit is placed there.
- With an unpushed commit, two decisions stay here and cost the peer exactly
  two fetches, and the peer still lacks the commit.
- An inspect through a read-only link answers and starts no fetch. One through
  a full-access link starts one, and the peer then holds the commit.
- A peer that answers with `fleetRevision`, as the older patch does, is never
  placed on.
- A peer whose project has another repository as canonical key and this one as
  `origin` is placed on. With a second project that matches by canonical key,
  the launch goes to that one.
- A peer that loses the commit between the decision and the launch refuses it.
  The task fails with "The requested checkout changed before launch.", the
  child never launches and the key ends `withdrawn`.
- A placed child whose run fails ends the task failed. Its key ends
  `finished` and holds nothing on the board.
- T3's real launch of that worktree request, on a repository whose root is on
  another branch with an untracked file, makes a new worktree whose `HEAD` is
  the asked commit, on the branch `fleet-<key>`, with a clean status. It never
  calls the branch-name model, and the root's commit, branch and status do not
  change.
- The same launch with a setup script that exits 1 ends the run `failed`, keeps
  the worktree and its branch, and leaves the root as it was.
- With this machine idle and both peers out of CPU, the child starts here and
  Fleet's record for the key is `ran_locally` with a verdict for all three.
- With a peer that has more room, the child starts on that peer once.
- Every parent the proof builds waits out a retry's back-off before it stops,
  then checks each of its decisions that stayed here: exactly its reserves for
  that request ID reached the broker, one unless the case says how many and
  why, and nothing else. A proxy in front of the broker counts each request
  where it arrives, before any reply.
- With the broker down, the child starts here at once. With a broker slower
  than the deadline, it starts here when the deadline passes, and the grant
  stays held. Five slow links start it here once the 2 seconds pass. A failing
  link read and a token file that never answers also start it here inside the
  deadline.
- With east answering at once and west stalled, the child is placed on east
  a little over 2 seconds in.
- After a lost reply to a grant, the child starts here and never on the peer.
  T3 sends nothing more for that decision, also after a parent restart and
  after a token change, and the hold stays as Fleet recorded it.
- With one database file shared by the link store and task creation, and any
  link update holding its writer for about 7 seconds, the child starts here,
  once, with no Fleet state and no reserve, and the link's last-reached time
  is written. The case records the time and asserts no speed. A `ran_locally`
  reply that arrives at the edge of the deadline starts the child here.
- A task the previous patch queued, with four peers whose machine reads take
  8 seconds linked before a healthy one, is launched on the healthy peer. Each
  follower read has its own 8 seconds, as on main.
- A link list that finishes just past the 2 seconds starts no peer read, and
  the child starts here.
- A peer whose answers carry a renewed link expiry during sampling is launched
  on after the old expiry has passed, and the renewed expiry is stored. After
  a decision to stay here, the stored expiry, label and last-reached time match
  what the peer reported.
- When this machine's own read finishes just after the 2 seconds, before the
  bound's timer runs, the child starts here and no reserve is sent. Every run
  also checks that a sample done at 1,999 ms counts and one done at 2,000 ms
  does not.
- A first call interrupted as its task is recorded, with a retry queued for
  the same request ID, gives the request's turn back, and the retry gets that
  task. A call that stayed here, interrupted at its local accept, also gives
  the turn back to a second call. Both cases also passed on the code before
  their fixes. Only a planted interrupt at the gap each fix closes failed
  there.
- The startup scan, run the moment a task placed on a peer is recorded,
  launches its grant once and does not fail the task.
- With the wall clock stepped back 3 seconds during sampling and the grant
  arriving 6 real seconds later, the child starts here when 5 real seconds
  have passed, and the grant stays held.
- After a lost grant, the board lists its key with its environment and
  `decided_ms`, and `task_status` shows no `placementKey` for the delegate.
- A retry of a running peer delegate whose task read fails starts nothing,
  returns nothing and gets an error. A retry during a slow local start gets
  the same task.
  A retry with another model after a lost grant runs here as an ordinary
  delegate with that model, sends only its own reserve, and leaves the first
  hold alone.
- Two refusals (an unknown field, as a broker older than `local` gives, and a
  key known for another project) start the child here and send nothing more.
- If this machine's own read fails, no reservation is sent. A peer whose read
  fails is left out, and another peer is still chosen.
- A provider the project disables gives this machine a `no_model` verdict, and
  the delegate is refused exactly as the ordinary path refuses it.
- A burst of three spreads over both peers and starts the overflow here. A
  task the previous patch queued survives a restart and launches on the peer
  that frees up, never here.
- A property checks the one decision for any reply or none and any elapsed
  time. Five planted mutants, one per condition for a peer (the deadline,
  another machine, the provider, the model, a sampled peer), each fail it.
  Every run also checks 4,999 ms, which may place, and 5,000 ms, which may not.

The runner also reverses the release order with review tasks, keeps the parent
alive, drops one accepted launch response, cancels a running task twice before
a restart, and holds a granted task before its launch, cancels it and injects
HTTP 503 on the first return. Cases that lose a grant send `not_started` for
it at the end, since the test knows no child runs. After the run every slot ever granted is finished or returned, and
every `ran_locally` key holds nothing.

Measured on 2026-12-16 in one full run of the loopback proof at commit
`edf7e47`. These times are for the whole `delegate_task` call, which includes
the checks before the decision and the record after it. The 5 and 2 second
budgets bound only the decision's waits.

| Case | `delegate_task` (ms) |
| --- | --- |
| Stayed here, no peer has the commit | 109 (ordinary delegate 15) |
| Stayed here, `ran_locally` | 115 (ordinary delegate 6) |
| Placed on a peer | 118 |
| Broker down | 85 |
| A failing link read | 37 |
| A stalled peer, the other placed on | 2040 |
| Five slow links | 2059 |
| This machine's sample past 2 seconds | 2066 |
| Link list past 2 seconds | 2076 |
| Broker slower than the deadline | 5031 |
| Token file never answers | 5040 |
| Wall clock stepped back 3 seconds | 5046 |
| A link write holding the database writer | 7949 |

These times exclude real networking, inference and large working trees.

## Configuration and recovery

For an isolated integration, upgrade the desktop board reader before upgrading
the broker (older desktop readers reject the new `hold_ttl_ms` and
`max_clock_skew_ms` fields as unknown), then update the broker, then the T3
servers. A broker older than this
patch refuses the `local` field, so every delegate stays on its own machine and
nothing is placed. Patch the parent and every participating peer.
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

Read a key's last recorded inputs, holds and exclusions with `status`. A
delegate that stayed here shows no `placementKey` in `task_status`, so its key
is found only on the board. Missing reads produce no sample.

```sh
echo '{"op":"status","key":"<key>"}' | fleet thread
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
held key. Fleet records each hold's fixed deadline (`granted_ms + hold_ttl_ms`
at grant time), durably marks it expired when a write transaction reclaims or
reports past-deadline capacity, and refuses late `finish` or `not_started`
reports for expired holds or stale fences without mutating the store. The
current T3 patches do not yet echo `fence` from `launch` or pass
`"allow_expired": true`; Fleet accepts omitted fences on live holds and answers
`withdrawn` for expired holds to non-opted-in callers so unchanged T3 followers
decode the reply and take their normal closed-placement path without launching.

Because the current T3 client reports only terminal completion (with no hold
renewal while a child runs), a child that legitimately runs longer than
`hold_ttl_ms` loses its broker reservation while it is still running, its late
`finish` report is refused, and a delayed launch can start after its hold was
already reclaimed. Real host or provider load can therefore exceed the
configured broker limit in those cases. The bounded model of one request ID,
what it checks and what it leaves out, is described in
[verify-fleet-scheduler](../../.agents/skills/verify-fleet-scheduler/SKILL.md).

### Lost slots

- Fleet's board lists every live hold, with its environment, in `holds`,
  whatever the limit, and counts durably expired holds under `totals.expired`.
  A hold that no write transaction has expired yet has not had its capacity
  reclaimed, so the read-only board still shows it as `held`. Times live in
  `requests`, which lists only the newest decisions, up to `limit` and never
  more than 500, so an older grant has no `decided_ms` in the reply. A call
  that stayed here without sending a reserve has no board entry at all.
- `status` shows one key (answering `expired` when `"allow_expired": true` is
  passed after a write has expired it, or `withdrawn` for legacy callers and for
  an expired hold that `prepare-downgrade` has marked).
- `not_started` returns a live key's slot before expiry. Fleet takes the
  caller's word that no child runs for it.
- Neither Fleet nor T3 can tell an operator when a live held key has no
  delegate that could still launch. A parent can hold a grant in memory between
  the reserve and recording its task. Unconfirmed holds become reclaimable
  automatically after `hold_ttl_ms` instead of holding capacity forever, though
  a slow live child or delayed launch can still outlive the hold as noted above.
- Leaving a lost slot held costs one slot of placement capacity until
  `hold_ttl_ms` elapses and a write transaction reclaims it.

```sh
curl -s -H "Authorization: Bearer $(cat /path/to/private/token)" "$T3_FLEET_SERVER/v1/threads?limit=500"
echo '{"op":"status","key":"<key>","allow_expired":true}' | fleet thread
```

To roll back or downgrade the broker to a pre-lease binary:

1. Stop new submissions, drain or cancel pending T3 tasks, and finish or
   withdraw every live hold.
2. Stop `fleet serve` and record durably expired holds before starting the
   older binary. A pre-lease broker ignores `expired_ms` and counts every
   stamped expired row as a live hold (answering `waiting` even with zero live
   holds, and accepting late `finish` reports). Inspect first (dry run):
   `fleet thread-store --config <service.toml> prepare-downgrade`
   Then record all stamped expired rows in the `withdrawn` table (refuses if
   any live holds remain):
   `fleet thread-store --config <service.toml> prepare-downgrade --apply`
3. Start the pre-lease broker (it must be a version that understands both
   `withdrawn` and `ran_locally`, because an older broker counts withdrawn
   permits as held and reads a `ran_locally` key as waiting). An older broker
   writes new holds with `NULL` lease metadata; if re-upgraded later, the new
   broker backfills those rows on the next write by the same safe rule.

Clear the allowlist and restart the isolated parent when ending the experiment.
In the other direction, a key that main's broker left `waiting` can end as
`ran_locally` when this patch ends it. Discard the disposable checkout only
after the experiment ends. Production services remain unchanged.

## Nightly updates for participating T3 servers

The optional builder produces a private **server** feed for T3's managed
updater. It never writes a machine's service state, CLI, database or policy.
T3 owns the update, including its compatibility check, database backup and
trial restart. Fleet still chooses the machine for an eligible delegate.

### Choose what to release

[`release.json`](release.json) names what both builders publish: one upstream
nightly, its exact commit, a Fleet revision and the SHA-256 of each patch. A
merge that changes it is a release. Nothing else is, so a new T3 nightly
changes nothing here.

| Goal | Change |
| --- | --- |
| Ship a Fleet fix | Change the patches and raise `revision` by 1 |
| Undo a Fleet fix | Restore the earlier patches and raise `revision` by 1 |
| Move to a newer T3 | Rebase the patches, update `upstream` and `commit`, and return `revision` to 0 |

Then copy the new digests into `patches`. The offline tests fail until they match.

```sh
shasum -a 256 integrations/t3/*.patch
```

Revision 0 has the upstream version, such as `0.1.18-nightly.20261223.6670`.
Later revisions put three digits after its last number, so revision 1 is
`0.1.18-nightly.20261223.6670001`. T3 accepts no other form as a nightly, and
it installs only a higher version. That is why an undo is a new release.

A nightly from the same date as the current one ranks below its revisions. Start
such a move at revision 1. Desktops then stay on the earlier nightly, so prefer
a later date. Both builders refuse:

- a version or an upstream nightly older than any they published, including a
  withdrawn one, because a server can still run it
- a revision that `main` used before for other patches or another commit
- patches that `release.json` does not name
- a shallow checkout, which cannot show that history

### Build and publish

Use a native builder per platform (Apple silicon macOS or Linux x64/arm64).
Use the Node and pnpm versions pinned in the T3 release, plus Git, Python
3.10+, Cargo and the native T3 release prerequisites. Linux needs the Ubuntu
archive tools, patchelf, dpkg-query and libatomic1. Run from a trusted Fleet checkout on a dedicated
builder with no credentials for deployment. The upstream build runs code.
On macOS local builds are ad hoc signed.

```sh
python3 -B integrations/t3/update.py detect
python3 -B integrations/t3/update.py promote --channel-dir /path/to/private/builds
python3 -B integrations/t3/update.py verify --channel-dir /path/to/private/builds
```

For unattended checks, run the following foreground job on each builder
under its service manager. It checks immediately, then one hour after each
attempt. A failed build leaves the existing feed in place and logs the error.
It also sends one alert through `~/.local/bin/t3route ping --bot homelab`,
naming the machine, the version and the failed step, such as `patch`. The
alert repeats only when the version or the step changes, or after a good
build. A failed delivery is logged as `ALERT DELIVERY FAILED` and sent again
on the next check. A build that hangs sends no alert.

`drift` checks that the Fleet patches still apply, in order, to the tip of
upstream's default branch. `watch` runs it once per check, after `promote`.
When a patch stops applying, it sends one `Fleet T3 patch drift` alert that
names the patch and the file. Releases on the pinned nightly are not affected.
It alerts again only when the patch or the file changes, or after a clean check.

```sh
python3 -B integrations/t3/update.py watch --channel-dir /path/to/private/builds
```

Each check runs `promote`. It builds the release that the checked-out Fleet
commit names, from a private copy of that commit. Uncommitted edits, and a
checkout that moves during the build, have no effect. An unchanged release
needs no rebuild. `detect` prints the newest upstream nightly and changes nothing.
Tag mismatches, patch conflicts, failed proofs and broken packages stop
the update. If the patch no longer applies, review it against the new source
before retrying. Never change the bytes of a published version.

Promotion applies both `automatic.patch` and `nightly.patch`. It runs the linked Fleet proof, T3's update and recovery tests, the
native build and T3's archive smoke test. It sets the exact release version
before packaging, checks the archive and writes its SHA-256 checksum.
One atomic link change exposes the complete release. Concurrent runs on
one builder serialize. Give each platform one local writer.

Serve **only** the platform's `current` directory over private HTTPS, for
example `/path/to/private/builds/darwin-arm64/current`. The web server must
follow the link on each request and allow links to older validated archives.
Keep the parent build directory private. You can run the built-in loopback
server behind a private HTTPS reverse proxy such as Tailscale Serve:

```sh
python3 -B integrations/t3/update.py serve --channel-dir /path/to/private/builds --port 18451
```

The feed contains the platform's `nightly-*.yml`, a manifest and
`v<version>/SHA256SUMS` beside the native archive. The manifest records the
upstream version and commit, the Fleet revision and commit, and the patch,
archive and executable digests. Compare each platform's manifest commit and
patch digests before enabling an update across machines.
Each snapshot links earlier validated versions so a download already in
progress can finish. T3's **Update server** button requests the desktop's
exact version, so it works only for a nightly that Fleet published at revision
0. A server on a later revision is newer than the desktop and gets no prompt.

### Let T3 install and recover

For dedicated background servers, merge the following update settings into
the existing [T3 managed policy](https://github.com/pingdotgg/t3code/blob/main/docs/user/managed-policy.md).
Use the HTTPS endpoint for that server's platform. This example is a complete
minimal document for a machine without a policy.

```json
{
  "schemaVersion": 1,
  "organization": "Fleet",
  "limits": {
    "updates": { "mode": "auto", "feedUrl": "https://updates.example.test/t3/darwin-arm64/" }
  }
}
```

Validate with `t3 policy check <file>`. On a dedicated service machine use
the existing policy source, or the admin-owned policy file at
`/Library/Application Support/T3Code/policy.json` on macOS or
`/etc/t3code/policy.json` on Linux. After a planned restart, confirm the
loaded policy with `t3 policy show`. T3 now checks the mirror for ordinary
updates. An unpublished target must fail instead of downloading stock T3.

### Enroll a background server once

Use a fresh service home for a trial. A service unit belongs to one user,
so never install a second unit over an existing service for that user.
Local builds support direct LAN or Tailscale connections. They lose T3
Connect unless you supply the correct public settings for your deployment
at build time or in `service.env` before switching. Those settings are
`T3CODE_RELAY_URL`, `T3CODE_CLERK_PUBLISHABLE_KEY` and
`T3CODE_CLERK_CLI_OAUTH_CLIENT_ID`. Verify connectivity before rollout.

1. Start with a newer, uncached version from the private feed. A cached
   stock executable can have the same version. On a fresh home, use the
   validated native archive or `t3 update --channel nightly` with the loaded
   policy. Moving from stable requires an explicit track change.
2. Compare the staged executable's SHA-256 with `executableSha256` in the
   versioned manifest. Run `t3 service install` with that verified binary.
   The Fleet installer uses the managed policy mirror first, then
   `T3CODE_RELEASE_BASE_URL` in the process environment or in `service.env`.
   The stock installer can fetch stock T3 even when a policy is set.
   An install started inside T3 can move to a separate process, through
   systemd on Linux and launchd on macOS. Set the mirror in policy or save the
   matching URL in `service.env`
   so that process can find the same feed without inheriting the shell.
3. Put the literal values in `<T3CODE_HOME>/service.env` before the first
   start. On parents include the three `T3_FLEET_*` settings from
   [Configuration and recovery](#configuration-and-recovery). Launch agents
   and systemd services do not inherit shell exports. On every participating
   service without a policy mirror, include the release URL. Automatic
   installs require both the managed policy mirror and a UTC maintenance
   time. A service can also use the same URL for repairs.

   ```dotenv
   T3CODE_RELEASE_BASE_URL=https://updates.example.test/t3/darwin-arm64/
   T3_FLEET_UPDATE_UTC=03:15
   ```

4. Check the running version, policy, project, placement and returned result
   on one drained server before enrolling others. Keep both ends compatible.
   Stagger maintenance times. A successful update restarts T3 and can pause
   active work. Omit the time to leave restarts manual. The scheduler uses
   the next UTC occurrence, never an immediate update at startup.

At the scheduled minute each enrolled nightly background server reads the
platform manifest over HTTPS. It requests only a newer nightly through
T3's own update service. The service checks the exact version, platform and
executable hash even on cache hits, then runs T3's database preflight and
hands off to its service launcher. A failure retries at the next window.
The builder and the per-service schedule are separate opt-ins. In a Fleet
nightly, manual server updates, CLI updates and service installation use the
same manifest and executable checks even without a scheduled time. A cached
stock executable blocks that version. Wait for a newer verified build in
that case. A stock CLI does not include these checks.

### Hold the desktop to published builds

T3's **Update server** button asks each server for the desktop's own version.
A stock desktop takes a new nightly the moment upstream ships it, before any
builder has published it, so that request fails. The Apple silicon builder's
feed server therefore also answers under `/desktop/`. That feed offers the
desktop the newest nightly that both the macOS and the Linux x64 builder serve
at revision 0, built from the same upstream commit and the same patch digests.
Fleet revisions are for servers only. The
desktop still downloads the official signed app from GitHub. The feed only
chooses the version.

`serve` runs the code it started with. After you update its checkout, restart
it before you publish a release that needs the new code. A feed server from
before Fleet revisions answers every desktop update check with 503 once
revision 1 is out, until it restarts.

1. On the Apple silicon builder, write the full HTTPS address of the Linux
   x64 feed, such as `https://updates.example.test/t3/linux-x64`, to
   `.desktop-peer` in the platform's private build directory, for example
   `/path/to/private/builds/darwin-arm64/.desktop-peer`. The feed server reads
   it on each request and never serves it.
2. On each desktop machine, point the managed policy at the `/desktop/` feed.
   The policy file needs an administrator to write it.

   ```json
   {
     "schemaVersion": 1,
     "organization": "Fleet",
     "limits": {
       "updates": { "mode": "auto", "feedUrl": "https://updates.example.test/t3/darwin-arm64/desktop/" }
     }
   }
   ```

3. Quit and reopen the desktop. T3 reads the policy only at launch.

`nightly-mac.yml` returns 503 while no nightly is published on both builders
or while the Linux mirror cannot answer, and the desktop stays on its version.
The managed policy is machine-wide, so a stock `t3 update` on that machine
reads the same feed. It gets a redirect to the stock archive for a shared
nightly and 404 for any other version. Give a desktop machine this `/desktop/`
feed, never the server feed, which has no desktop installers.

The gate covers the nightly track of the Apple silicon desktop. The stable
track gets 404. The track switch in Settings reads the public npm registry
and can still ask a server for a version that Fleet has not built.

### Withdraw a bad release

```sh
python3 -B integrations/t3/update.py channel-rollback --channel-dir /path/to/private/builds
```

This switches the feed back to its validated predecessor. The next scheduled
check refuses to republish the withdrawn build. A newer release can proceed.
This command leaves installed servers alone. To bring them back too, publish
the earlier patches as [the next revision](#choose-what-to-release), above the
withdrawn one. It has the same upstream commit, so it crosses no T3 database migration.

T3's service launcher backs up the database before a trial and restores it if
the trial fails. After a
successful migration an older binary may refuse the database. For example,
nightly 6171 cannot open migration 137 written by 6183. Preserve any newer
work and roll forward with a corrected build in that case. Never swap a live
binary or overwrite the database to match the feed.
