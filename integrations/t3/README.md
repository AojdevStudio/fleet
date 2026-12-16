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

This checks placement alone. For both patches and the native update tests,
use [the nightly builder](#nightly-updates-for-participating-t3-servers).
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
Without it, CI runs the offline update tests, checks the patch and Python syntax, and runs the Rust tests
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

`drift` checks that the Fleet patches still apply, in order, to the tip of
upstream's default branch. `watch` runs it once per check, after `promote`.
When a patch stops applying, it sends one `Fleet T3 patch drift` alert that
names the patch and the file, before a nightly is blocked at the patch step.
It alerts again only when the patch or the file changes, or after a clean check.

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
