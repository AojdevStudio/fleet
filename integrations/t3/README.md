# Automatic placement for T3 delegates

T3 owns the queue, thread, cancellation, result and parent wake. Fleet chooses
one machine and holds one slot. The agent uses its normal tool.

```json
{"task":"Read the repository and explain how retries work.","role":"research","clientRequestId":"retry-review-1"}
```

This is a source patch for an isolated experiment. It does nothing to installed
T3 servers. It targets [T3 at 05f5f232](https://github.com/pingdotgg/t3code/tree/05f5f232e6c08c39f74124dfcb7d13fe9847d31f).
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
2. T3 decides once where the delegate runs, before one 5 second deadline. The
   deadline starts after the checks in step 1, which include the repository
   identity and a clean-checkout check of up to 3 seconds. Reading the links,
   reading the Fleet token, every sample and the reservation all get only what
   is left of it. T3 measures it on the monotonic clock, so a step of the
   wall clock neither lengthens nor shortens it. It reads up to four reachable full-access links at once and
   this machine at the same time. For each it gets the repository key, exact clean commit, provider
   instance, model, runtime mode, active thread count, disk, CPU, available
   memory and pressure. This machine's readings go through the same conversion
   as a peer's. Its eligibility comes from the checks an ordinary local
   delegate runs, including the project's provider switch. If this machine's
   own read fails or times out, the delegate stays here and no reservation is
   sent. A peer whose read fails or misses the deadline is only left out, and
   the others still compete. The task text stays in T3.
3. T3 sends one reservation with `local` set to this machine. Fleet checks
   freshness, project permissions, protected resources and existing holds in
   one SQLite transaction. It ranks the slots left on each machine under its
   shared physical machine limit. It uses guest readings for a VM. It does not
   resize guests or measure other guests through the hypervisor.
4. If Fleet grants a peer, T3 records the task with that grant and returns its
   ID. Repeat the same request ID in the same caller namespace to recover it.
   The selected peer checks Git again and invokes its own thread launch handler.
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
returns to T3's ordinary path. T3 sends Fleet nothing more for that key, in
the foreground or later. The decision keeps no state of its own. Its peer
calls update each link's last-reached time in T3's database, as every peer
call does. Nothing the decision waits for can hold the delegate past the
deadline: a read whose database write stalls is given up when the deadline
passes, and the write then finishes on its own.

That has a cost. In four ways a slot stays held at Fleet with no child, and
nothing returns it automatically:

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
- The parent restarts between recording a Fleet task and launching it. The
  slot stays held for investigation, as before.

Each costs one slot of placement capacity, never a second child. A later call
with the same request ID does not reuse or return it: Fleet answers it `held`,
and a held key never authorizes another launch, so that call runs here. A
grant that a cancelled task never launched goes back on its own with
`not_started`. To return a lost slot, follow
[Find and return a lost slot](#find-and-return-a-lost-slot).

An explicit environment or project, a driver selection, worktree isolation,
other roles, a linked parent, tool overrides, a dirty or unreadable checkout,
projects outside the allowlist and a request ID the ordinary path already took
keep T3's normal path. Composer drafts,
schedules, native subagents, direct launches and commands run by children
bypass this integration. The research and review roles indicate intent.
They do not make a shared checkout immutable or restrict filesystem writes.
The revision check is a point-in-time check. There is no checkout lock.

## Isolated verification

This checks placement alone. For both patches and the native update tests,
use [the nightly builder](#nightly-updates-for-participating-t3-servers).
Start at the Fleet repository root. Use an empty scratch directory and the
toolchain pinned by T3. The proof creates its own disposable configuration,
loopback servers, Git copies and SQLite state. It writes one generated test
inside the disposable checkout. It does not require a provider account.

```sh
export T3_SOURCE="$(mktemp -d)/t3"
git init -q "$T3_SOURCE"
git -C "$T3_SOURCE" fetch -q --depth 1 https://github.com/pingdotgg/t3code.git 05f5f232e6c08c39f74124dfcb7d13fe9847d31f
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
separate Git copy. A restart rebuilds the parent services over the same
database and state directory. It does not simulate a power cut or run a model.

On the patch before this design, 18 of the first 19 cases failed, because the
delegate was recorded as a Fleet task and waited. Each case added since failed
on the code before its fix. With this patch:

- A parent one commit ahead of both peers starts its child here at once. Its
  record matches an ordinary delegate, and cancel, parent Stop and a restart
  end it as they end the ordinary control.
- With this machine idle and both peers out of CPU, the child starts here and
  Fleet's record for the key is `ran_locally` with a verdict for all three.
- With a peer that has more room, the child starts on that peer once.
- Every case that stays here finishes through one helper. Before the case's
  parent stops, and after a retry's back-off, it checks that T3 sent the
  broker nothing but reserves for that request ID. The fixture counts each
  request the broker receives, by key.
- With the broker down, the child starts here at once. With a broker slower
  than the deadline, it starts here when the deadline passes, and the grant
  stays held. Five slow links, a failing link read and a token file that never
  answers each also start the child here inside the deadline.
- After a lost reply to a grant, the child starts here and never on the peer.
  T3 sends nothing more for the key, also after a parent restart and after the
  token changes, and the hold stays as Fleet recorded it.
- With every write of a link's outcome stalled for 8 seconds and unable to be
  interrupted, as a write T3's SQLite worker has posted, the child still starts
  here inside the deadline. So does a `ran_locally` reply that arrives at the
  edge of the deadline.
- With the wall clock stepped back 3 seconds during sampling and the grant
  arriving 6 real seconds later, the child starts here when 5 real seconds
  have passed, and the grant stays held.
- The steps in [Find and return a lost slot](#find-and-return-a-lost-slot)
  find two lost grants that fill a peer and return both. A delegate is then
  placed on that peer, and its running child keeps its own hold off the list.
- A retry of a running peer delegate whose task read fails starts nothing,
  returns nothing and gets an error. A retry during a slow local start gets
  the same task (also with a 61 second start, `FLEET_SLOW_ACCEPT_MS=61000`).
  A retry with another model after a lost grant runs here as an ordinary
  delegate with that model, sends only its own reserve, and leaves the first
  hold alone.
- Both refusals Fleet can give a reserve here (an unknown field, as a broker
  older than `local` gives, and a key known for another project) start the
  child here and send nothing more.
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

The runner also reverses the release order with review tasks, keeps the parent
alive, drops one accepted launch response, cancels a running task twice before
a restart, and holds a granted task before its launch, cancels it and injects
HTTP 503 on the first return. Cases that lose a grant return its slot by hand
at the end. After the run every slot ever granted is finished or returned, and
every `ran_locally` key holds nothing.

Measured on 2026-12-16 over two runs of the loopback proof on this patch,
`delegate_task` took 75 to 103 ms when the delegate stayed here (four calls,
median 80) against 6 to 12 ms for an ordinary delegate, 73 and 76 ms when
placed on a peer, 60 ms with the broker down, and 5024 to 5047 ms with a
broker, five links, a token file or a link store write slower than the
deadline, or a wall clock stepped back. In an earlier timing of each step,
sampling took a median 40 ms (peers and this machine read at once), the
checkout check 16 ms (two Git processes, as before this change) and the
reservation 2 ms. Over real links the slowest peer read sets the sampling time,
and the 5 second deadline caps the whole decision. These times exclude real
networking, inference and large working trees.

## Configuration and recovery

For an isolated integration, update the broker first, then the T3 servers. A
broker older than this patch refuses the `local` field, so every delegate
stays on its own machine and nothing is placed. Patch the parent and every
participating peer.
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
see the last recorded inputs, holds and exclusions. Only a task placed on a
peer has one. A delegate that stayed here is an ordinary task. Fleet keeps its
decision under the key as `ran_locally`, or as `held` for a lost grant. Missing reads produce no
sample.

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
of one request ID checks one child per request, that a Fleet task never
starts here, that only a call's own `launch` places it, that a slot held with
no child is reached only through the paths named above, and that every call
ends with a child, a launch or a visible failure. It does not check whether a
launched child is still running, and it does not prove all network
interleavings.

### Find and return a lost slot

A slot that a lost grant holds has no key in T3: a delegate that stayed here
shows no `placementKey`. Find it on Fleet's board instead.

1. Read the board with the broker's token. `holds` lists every key that holds
   a slot, with its environment, whatever the limit. Each entry in `requests`
   gives the key's `project`, `model` and `decided_ms`.

   ```sh
   curl -s -H "Authorization: Bearer $(cat /path/to/private/token)" "$T3_FLEET_SERVER/v1/threads?limit=500"
   ```

2. Find the keys a running child accounts for. On every patched T3 parent,
   read `task_status` for each delegate of each parent thread. A delegate
   placed on a peer shows its `placementKey`, and while its status is not
   `completed`, `failed`, `cancelled` or `interrupted` its child runs on the
   machine in `remoteChild.environmentId`, or waits to launch there. Those keys
   are in use. A held key that no such delegate names, on any parent, is a lost
   grant.
3. Check each lost key with `status`. It must answer `held` with the same
   environment.

   ```sh
   echo '{"op":"status","key":"<key>"}' | fleet thread
   ```

4. Return it with `not_started` and that environment. The board then no longer
   lists the key, and Fleet can grant its slot again.

   ```sh
   echo '{"op":"not_started","key":"<key>","environment":"<environment>"}' | fleet thread
   ```

Read every parent before step 4. A key from a parent you did not read looks
lost from the others.

To roll back, stop new submissions, drain or cancel pending T3 tasks and
reconcile holds first. Clear the allowlist and restart the isolated parent.
Keep the broker data and a version that understands withdrawn keys. The old
broker would count withdrawn permits as held. It reads a `ran_locally` key as a
waiting one, which holds nothing. In the other direction, a key that main's
broker left `waiting` can end as `ran_locally` when this patch ends it. Discard the disposable checkout
only after the experiment ends. Production services remain unchanged.

## Nightly updates for participating T3 servers

The optional builder produces a private **server** feed for T3's managed
updater. It never writes a machine's service state, CLI, database or policy.
T3 owns the update, including its compatibility check, database backup and
trial restart. Fleet still chooses the machine for an eligible delegate.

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
on the next check. A failed read of the release index only logs, and a build
that hangs sends no alert.

```sh
python3 -B integrations/t3/update.py watch --channel-dir /path/to/private/builds
```

Each check runs `promote`.
It reads the public GitHub releases index and selects the newest published
nightly by version. An unchanged release needs no rebuild. Missing commit
IDs, tag mismatches, patch conflicts, failed proofs and broken packages stop
the update. If the patch no longer applies, review it against the new source
before retrying. Never change the bytes of a published version.

Promotion applies both `automatic.patch` and `nightly.patch`. It runs the linked Fleet proof, T3's update and recovery tests, the
native build and T3's archive smoke test. It sets the exact nightly version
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
`v<version>/SHA256SUMS` beside the native archive. Compare each platform's
manifest commit and patch digests before enabling an update across machines.
Each snapshot links earlier validated versions so a download already in
progress can finish. T3's **Update server** button requests the desktop's
exact version. That version must still be available in the feed.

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
   On Linux, an install started inside T3 can move to a separate systemd
   process. Set the mirror in policy or save the matching URL in `service.env`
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
desktop the newest nightly that both the macOS and the Linux x64 builder
serve, built from the same upstream commit and the same patch digests. The
desktop still downloads the official signed app from GitHub. The feed only
chooses the version.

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
This command leaves installed servers alone. T3's service launcher backs up
the database before a trial and restores it if the trial fails. After a
successful migration an older binary may refuse the database. For example,
nightly 6171 cannot open migration 137 written by 6183. Preserve any newer
work and roll forward with a corrected build in that case. Never swap a live
binary or overwrite the database to match the feed.
