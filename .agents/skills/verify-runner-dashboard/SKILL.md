---
name: verify-runner-dashboard
description: Launch Runner Dashboard's React UI in an isolated browser preview (Vite + the demo fleet fixture), drive it with agent-browser, and save screenshot, accessibility-tree and text proof. Then build the desktop app and look at its real window through voxl. Use to prove a UI change works end to end (sidebar, fleet overview, machine and runner panes, queued jobs, Add host), and to see native looks such as window vibrancy, without changing real machines or GitHub.
---

# Verify Runner Dashboard

Runner Dashboard is a Tauri desktop app. Its React UI also runs in a plain browser: outside Tauri,
`src/lib/tauri.ts` serves every read from `src/fixtures/demo-fleet.json` (a fictional fleet,
`acme-demo`, `*.demo.ts.net`) and every desktop-only command fails or stays disabled. That
browser preview is the surface this skill drives. It runs the same components, navigation and
derivation output as the app, with no network access beyond its own Vite server.

All commands below run from the repository root. The helper is
`.agents/skills/verify-runner-dashboard/scripts/verify.sh` (also reachable through
`.claude/skills/verify-runner-dashboard/scripts/verify.sh`). Call it `V` in a shell:

```sh
V=.agents/skills/verify-runner-dashboard/scripts/verify.sh
```

## What this skill will not drive

Refuse these and say why. Do not work around them.

- **The user's running copy** of the desktop app. Look at the desktop app only through
  [Desktop proof](#desktop-proof): a build of this checkout that `desktop.sh` opens and quits
  itself, on a Mac where no other copy runs.
- **The local HTTP API** on port 47622. It exists only inside the desktop app.
- **Live actions:** Check now, Run checks, reviews, apply, retire, decommission, restart,
  Update, Settings edits, token entry. In the preview they are disabled or fail with
  `"<command>" is only available in the desktop app`. Prove their logic with the Rust and
  Vitest suites instead.
- **The user's own preview** on port 5487 (`pnpm dev`). Never attach to it, and never stop a
  process you did not start.

## Launch

```sh
$V launch
```

It installs JS dependencies when `node_modules` is missing, reserves the first free port in
5600-5699, starts Vite from this checkout with `--strictPort`, opens a private agent-browser
session (`vrd-<run id>`, viewport 1440x900) and waits until the sidebar
(`aside[aria-label="Fleet navigation"]`) renders. Ready means the port's only listener is this
run's Vite and that sidebar is on screen, not only that the port answers. It prints:

```
VRD_RUN=20261130-130151-64026-1234
url:      http://127.0.0.1:5600/
session:  vrd-20261130-130151-64026-1234
evidence: $TMPDIR/verify-runner-dashboard-501/evidence/20261130-130151-64026-1234
```

Pass that `VRD_RUN` to every later command, because each shell call starts fresh:
`VRD_RUN=<id> $V doctor`. `launch` always makes a new ID and ignores any `VRD_RUN` already
set. Runs are independent, so two agents can drive two runs at once.

In environments where each tool call runs in an isolated process lifetime and background processes
exit when the call ends, run launch, doctor, drive, capture and cleanup inside one shell invocation:

```sh
(
  set -e
  V=.agents/skills/verify-runner-dashboard/scripts/verify.sh
  out="$("$V" launch)"
  VRD_RUN="$(printf '%s\n' "$out" | awk -F= '/^VRD_RUN=/{print $2}')"
  [ -n "$VRD_RUN" ] || exit 1
  export VRD_RUN
  cleanup_on_exit() {
    rc=$?
    set +e
    "$V" cleanup
    cleanup_rc=$?
    if [ "$rc" -ne 0 ]; then exit "$rc"; else exit "$cleanup_rc"; fi
  }
  trap cleanup_on_exit EXIT
  "$V" doctor
  "$V" capture fleet-overview overview
)
```

Two launches never share a port. A launch reserves a port with a link at
`$VRD_ROOT/ports/<port>` that names its run, so a second launch skips it. When another process
takes the port first, Vite exits and the launch moves to the next port. A reservation whose run
folder is gone counts as free, and a launch reclaims it. Every reservation step holds an
exclusive lock on `$VRD_ROOT/ports/.alloc.lock`, so two launches never reclaim the same stale
link or delete each other's live one. `model/VerifyRuns.tla` models this flow (see Model below).

When a launch fails, it cleans up what it started. When that cleanup also fails, it prints
`VRD_RUN=<id>` on stderr, so you can run `cleanup` for that id. When the run state cannot be
written after Vite starts, launch stops that Vite and frees its port itself, because no
`cleanup` could find it.

Run state lives in `$VRD_ROOT/runs/<id>/` (`run.env`, `vite.log`). `run.env` holds plain
`KEY=VALUE` lines that the script parses as data and never runs. `VRD_ROOT` defaults to
`$TMPDIR/verify-runner-dashboard-<uid>` (`/tmp/verify-runner-dashboard-<uid>` when `TMPDIR` is
unset), made with mode 0700. Every command refuses a `VRD_ROOT` that is a symlink, group- or
world-writable, or owned by another user. Set `VRD_ROOT` to keep runs and evidence on a scratch disk of your choice,
and pass the same value to every command of a run.

**A Rust change to the views:** the preview shows the committed fixture, not live derivation.
Regenerate it first, as AGENTS.md says, and commit it with the change:
`cargo run -q -p fleet --example demo_json > src/fixtures/demo-fleet.json`. Vite reloads the
page on its own. Frontend edits also reload live.

## Doctor

```sh
VRD_RUN=<id> $V doctor
```

Read-only. Run it first, and again whenever anything looks off. It checks that the Vite process
is alive and is this run's, that the port belongs to that process, that the URL serves Runner
Dashboard, that the browser session is on that URL with the sidebar rendered, and that the page
shows demo data (footer `Demo · fictional machines`), and that the checkout's `HEAD` is still the
revision launch recorded. It prints the checkout and revision under test, and exits non-zero on
any `FAIL` line. Do not drive a run whose doctor fails. Clean it up
and launch a new one.

## Drive

`VRD_RUN=<id> $V browser <agent-browser args>` runs agent-browser bound to the run's session.
`agent-browser skills get core` documents the commands. The ones that matter here:

```sh
VRD_RUN=<id> $V browser click '[data-nav="machine:ts:nStudio"]'     # sidebar row
VRD_RUN=<id> $V browser get text '[aria-label="Breadcrumb"]'        # where you are
VRD_RUN=<id> $V browser snapshot -c -s main                         # accessibility tree of the pane
VRD_RUN=<id> $V browser fill 'input[placeholder="Filter"]' 'win'    # sidebar filter
VRD_RUN=<id> $V browser press ArrowDown                             # keyboard navigation
VRD_RUN=<id> $V browser get attr '[aria-current="page"][data-nav]' data-nav   # selected row
```

Stable handles, in order of preference:

| Handle | Where |
| --- | --- |
| `[data-nav="<selection id>"]` | Every sidebar row: `overview`, `load-balancing`, `projects`, `runners`, `queue`, `moving`, `retiring`, `add-machine`, `machine:<machine id>`, `runner:<runner key>` |
| `[data-machine="<name>"]`, `[data-tile]`, `[data-state]` | The fleet overview's machine cards, its other cards (`placement`, `runners`, `activity`, `projects`), and each health or configuration state |
| `aria-label` | `Fleet navigation`, the sidebar groups `Fleet`, `CI`, `Machines`, `Nodes`, `VPS`, `Storage` and `Runners`, `Machines and runners`, `Breadcrumb`, `Clear filter`, `Settings`, `Jobs`, `Collapse <machine>` / `Expand <machine>` |
| `[role=region][aria-label="<column>"]` | Job board columns `Running now`, `Up next`, `Stuck` |
| `aria-current="page"` | The selected sidebar row and the last breadcrumb |
| Headings | Pane title (`h1`) and its sections (`h2`), read from `snapshot -s main` |
| `[data-section="<h2 title>"]` | Each section of a page. A folded section opens with `[data-section="<title>"] button[aria-expanded]` |

Machine IDs and runner keys come from the fixture. List them with
`jq -r '.machines[] | "\(.id)  \(.displayName)  \([.runners[].key] | join(" "))"' src/fixtures/demo-fleet.json`.

The feature map in [`features/README.md`](features/README.md) has the recipe for each user
feature. Start from its baseline, and cover every entry point the feature file lists.

## Evidence

```sh
VRD_RUN=<id> $V capture <feature-id> <label>
```

It writes into `$VRD_ROOT/evidence/<run id>/<feature-id>/`:

- `<label>.png`: screenshot of the whole window.
- `<label>.aria.txt`: compact accessibility tree.
- `<label>.main.txt`: visible text of the detail pane.
- `<label>.hosts.txt`: every origin the page requested.
- `<label>.dirty.txt` (only when the checkout has uncommitted changes): `git status --short` and
  `git diff HEAD --`, paired with `<sha>-dirty` in `manifest.tsv` so uncommitted UI edits are
  never attributed to a clean commit SHA. Commit first for clean PR proof.

Then it writes the current row (time, feature, label, URL and revision) to `evidence/<run id>/manifest.tsv`,
replacing any earlier row for that same feature and label so each manifest row matches the files on disk.
Feature ids and labels use only letters, digits, `.`, `_` and `-`. The four files are written
to a staging folder first and replace earlier files under the same label only when every check
passes. It exits non-zero, with no manifest row and any earlier proof for that label untouched,
when:

- agent-browser cannot list the page's requests, or lists none.
- `<label>.hosts.txt` names any origin other than this run's `http://127.0.0.1:<port>`.
- The checkout's `HEAD` moved since launch. Commit first, then launch, so the manifest names the
  revision under test. After a new commit, clean up and launch a new run.

Proof standards:

- Drive the real user path: clicks, typing and keys on the page. Never call app internals or
  set store state from `eval`.
- Capture the action and the result. Record the state before the action when the change is
  about a transition, and after it.
- Assert what a user sees: headings, breadcrumb, selected row, counts, text. Demo timestamps
  are moved to "now" at load, so elapsed times differ between runs. Do not assert them.
- A preview proof covers the UI. It never proves desktop behavior (Tauri commands, polling,
  SSH, GitHub). Say which parts stay unproven.

## Cleanup

```sh
VRD_RUN=<id> $V cleanup
```

It closes the run's browser session, stops the Vite process it started and that process's
children (esbuild), checks that the port is free and the session is gone, releases the port and
deletes `runs/<id>/`. It never stops a process by name and never deletes `evidence/`.

It signals the recorded PID only when that PID is still this run's Vite: the same command and
port, started in this checkout. A reused PID is left alone and reported. Cleanup exits non-zero
and keeps `runs/<id>/` when:

- The process runs this run's Vite command but its working folder cannot be read, so cleanup
  cannot tell whether it is this run's. That Vite keeps running. Run cleanup again.
- A process it stopped still holds the port.
- `agent-browser session list` fails or still lists the session.
- `runs/<id>/` cannot be deleted. It never prints `stopped run` in that case.

Run it after every
run, failed ones included. `$V runs` lists run state still on disk, which shows a run someone
forgot to clean up.

Evidence folders are scratch. Copy what a PR needs (for example with the `pr-media` skill)
before the scratch disk ages it out.

## Desktop proof

The preview can't show native looks: window vibrancy and see-through glass, the traffic lights,
the title bar, menus. A change to any of them, or to how a page looks, is not done until you
have seen it in the desktop app. Never stop and ask the user to look. Look yourself, and show
them the screenshot.

The helper is `scripts/desktop.sh`, beside `verify.sh`. Call it `D`:

```sh
D=.agents/skills/verify-runner-dashboard/scripts/desktop.sh
$D build                      # pnpm tauri build into this checkout's own folder on AgentStorage
$D open                       # demo data, own HOME; refuses while any Runner Dashboard runs
$D open '{"seeThrough": 0}'   # the same, with extra settings saved before launch
$D shot "$EVIDENCE/desktop-1.png"
$D click 452 495              # screen pixels, read off the last shot
$D shot "$EVIDENCE/desktop-2.png"
$D quit                       # quits only the process this checkout's open started
```

`shot` uses [voxl](https://github.com/tembo/voxl) on this Mac (`127.0.0.1:16901`). It waits
until the screen stays still, then saves a PNG of the whole screen. Read the PNG to check it,
and crop it with `sips -c <h> <w> --cropOffset <y> <x>` to read small text. `click` sends a
click through voxl's web client, so voxl's own Accessibility grant does the input.
The voxl password comes from `~/.config/voxl/password`. It goes into a request header or a
stdin batch, never into a process's arguments. Setup and the password per Mac are in the homelab repo,
`mac-mini-server/voxl/README.md`.

Rules:

- Never send input with `osascript` or System Events from an agent shell. macOS answers with a
  permission question ("wants to control System Events") on the Mac's screen, and an
  unattended Mac leaves it there. Use `$D click`. If such a question is already on screen,
  click its `Don't Allow` with `$D click`.
- A new build may ask to find devices on local networks. Answer `Don't Allow` with `$D click`:
  the look does not need it, and the grant would stay with that build path.

- `open` gives the build its own HOME under the build folder, with `demoMode` on. It shows the
  demo fleet, polls nothing, and never touches the user's settings, history, cleared findings
  or alerts. The web view's saved folds still live in the user's WebKit storage for the app.
- The live actions listed above stay off-limits here too. Click only what changes the view:
  selection, folding and scrolling. Leave other apps' windows and dialogs alone.
- Run `quit` when you finish, also after a failure. It signals only the process ID that this
  checkout's `open` recorded, and only while that process runs this checkout's build.
- `build` refuses when `/Volumes/AgentStorage` is not mounted and `CARGO_TARGET_DIR` is unset.
- Look at both appearances when a change touches colour or glass: System Settings decides the
  appearance, so take the screenshot in the one the Mac is in and say which one it was.

### Live fleet run

Some features show only with live data: a real finding's brief for Fix in T3 Code, LAN-SSH
matching, pool places linked to machines, a live Recording read, and the source line's ages.
Drive them with `$D open-live` on an inventory you write for the run. Only its reads are safe:
it keeps notifications and T3 sends off, but it can't turn off the app's write controls.

```sh
$D open-live /path/outside/the/repo/fleet.toml \
  '{"orgs": [{"login": "<account>", "kind": "user", "auth": "ghCli", "repoScope": {"kind": "recent", "maxRepos": 10}}]}'
```

- Write the inventory outside the repository and delete it after the run. It names real
  machines. Use only machines this Mac already reaches with `ssh -o BatchMode=yes`: never accept
  a new host key for the run. Absolute paths for `[runner_up]`'s `config` and `program`, because
  the build runs with its own HOME.
- The build polls for real but changes nothing on its own: desktop notifications stay off, and
  `RUNNER_DASHBOARD_T3` names no program, so `Fix in T3 Code` stops at `The T3 Code command line
  tool (t3) isn't installed.` Choose `Copy brief`, then read the brief with `pbpaste`. If the
  clipboard stays empty, choose it again.
- Choose only selection, folding, scrolling, `Fix in T3 Code` and `Copy brief`. These still
  write: `Prioritize` changes a pull request's label on GitHub, and confirming Restart, Apply,
  Retire, Decommission or any other change review can change a machine (opening a review only
  reads it). `Clear`, `Maintenance for 1 hour`, `End maintenance` and Settings edits change the
  build's own state. Never choose any of them.
- Folds and sidebar groups you change are saved in the app's WebKit storage under your real
  account, which the installed app also reads. On a Mac where someone uses the app, put every
  fold and group you changed back to how it was before you quit.
- A finding to drive: give one host a runner that doesn't exist
  (`runners = [{ name = "probe", directory = "probe" }]`, with that host's labels). The
  read-only plan check raises `runner plan needs attention` for it.
- Proof per step: `$D shot` for the screen, `agent-desktop snapshot --app "Runner Dashboard"
  --compact --max-depth 40` for the accessibility tree, and the local API
  (`curl -s http://127.0.0.1:47622/v1/<machines|issues|pools|events>`) for the data behind it.
  Save all of it outside the repository.
- Click at pixels read off the latest `$D shot`. A click on the desktop wallpaper moves every
  window aside, and the first click after a shot may only bring the app forward. Check the next
  shot before you go on.
- Alerts need a machine offline for three minutes or a disk under 10% free. Don't cause either:
  report live alerts as unreachable unless the lab already has one.

## Model

`scripts/verify-models.sh` checks both models with the pinned everystate 0.4.3, in the verify loop
and in CI. Each model has a config that must pass and a config that plants a bug and must fail on
its named property, so a model that lost the ability to fail also fails the loop. Run one config
by hand from `model/` with `everystate -config <cfg> <spec>.tla`: exit 0 passes, 12 is a broken
invariant, 13 a broken liveness property.

### VerifyRuns

`model/VerifyRuns.tla` models concurrent launches picking ports, and their cleanup.
It includes reclaiming a stale reservation, which is one atomic step because of the port lock.
`VerifyRuns.cfg` must hold: every ready run is the only listener on its port.
`VerifyRunsPortRace.cfg` must fail: without the reservation and the owner check, two runs report
ready on one port (exit 12, `NoSharedPort`).

### AlertLifecycle

`model/AlertLifecycle.tla` models one machine's alert from raise to resolve: the offline and
low-disk clocks, fresh, stale and missing reads, the maintenance pause, the saved notification
queue, native delivery and acknowledgement, failed saves and app restarts. Fleet's alerts become
desktop and phone notifications, so a duplicate or a missed one costs the user. Covered code, as
of the pause fix (#48): `crates/fleet/src/monitoring/state.rs` (`observe_network`,
`observe_disks`), `crates/fleet/src/monitoring/store.rs` (`record`,
`acknowledge_notifications`, `maintenance`, `load`), `src-tauri/src/poller.rs` (record, then
send, then acknowledge, in order) and `src-tauri/src/notifications.rs`. The model checks the
design, not the Rust itself: when you change any of these, change the model to match and rerun
it. The Rust tests in `crates/fleet/src/monitoring/tests.rs` pin the implementation. "Accepted"
below means the native notification API took the request. The OS may still not display it.

One config per alert kind, because the kinds share only the pause and the queue:
`AlertLifecycleOffline.cfg` and `AlertLifecycleDisk.cfg` must pass, about 73,000 and 98,000
states. They check:

| Property | Meaning |
| --- | --- |
| `OneNotificationPerIncident` | The API never accepts two different alert notifications for one failure. |
| `NoRenotifyWithoutNewFailure` | After an alert resolves, nothing raises it again until the condition fails again. |
| `StaleNeverResolves` | Only a fresh "online" or "12% or more free" read clears an alert, never a stale read or a 10 to 12% one. |
| `MaintenanceSuppressesDelivery` | Nothing is queued or sent while the machine is paused. |
| `MaintenanceKeepsAlert` | A pause never stops an alert from being raised. |
| `NoDuplicateAfterRestart` | A restart never queues a second announcement for a failure whose announcement was saved. |
| `ReplayOnlyAfterLostAck` | The API accepts an already accepted notification again only once per lost acknowledgement. Refused retries in between are not limited. |
| `KeepsFailingRaises` (liveness) | A condition that keeps failing, read fresh, raises its alert and keeps it raised. Rounds that find no newer read in between count as fresh. |
| `KeepsFailingIsAnnounced` (liveness) | ... and from some point on, the API has accepted a notification for that open alert, once the machine is not paused. |

The planted configs must fail on exactly their property:

| Config | Planted bug | Must break |
| --- | --- | --- |
| `AlertLifecycleRenotify.cfg` | "Still offline" queued again every round | `OneNotificationPerIncident` (12) |
| `AlertLifecycleStaleResolve.cfg` | A round with no fresh read clears the disk alert | `StaleNeverResolves` (12) |
| `AlertLifecycleForgetAnnounced.cfg` | The saved journal drops `announced` | `NoDuplicateAfterRestart` (12) |
| `AlertLifecyclePauseDrop.cfg` | The code before #48: Pause dropped an open alert's unsent announcement | `KeepsFailingIsAnnounced` (13) |

The liveness properties assume fairness: rounds with fresh reads, a working disk and a due retry
keep coming (strong fairness), the API eventually accepts a request the app keeps retrying
(strong fairness), and an acknowledgement in progress finishes (weak fairness). A notification
API that refuses forever is outside them.

Two behaviours are deliberate, and each has a property that bounds it:

- **At least once, not exactly once.** The app removes a notification from its queue only after
  the API accepted it and the removal was saved. A crash or a failed save in between sends that
  notification again later. The other order would lose notifications instead.
  `ReplayOnlyAfterLostAck` proves each repeat needs its own lost acknowledgement, and
  `OneNotificationPerIncident` still counts a repeat as one notification, because it has the
  same id.
- **A notification already on its way can be accepted just after Pause.** The native call runs
  outside the store's lock, so a batch the poller took a moment before the click still goes out.
  `MaintenanceSuppressesDelivery` proves nothing is queued or dispatched from a paused machine.
  The batch is acknowledged by id, so it goes out again only if that acknowledgement is lost, as
  in the case above.

Bounds: failure delay 2 ticks, 2 failures, 1 restart, 1 failed save, 1 pause, per kind. Not
modelled: journals written before #48, whose open alerts have no announcement id (a request such
a journal still holds is dropped by a pause, as before #48), the desktop-notification preference (turning it off empties the queue on purpose),
SSH-unavailable events (history only, they never notify), target changes (they reset every
baseline), 30-day retention, the 256-request queue cap, and grouping a batch into one native
notification.

## Helpers

| Command | Does |
| --- | --- |
| `$V launch` | Start a run. Prints `VRD_RUN`, URL, session and evidence folder |
| `VRD_RUN=<id> $V doctor` | Read-only health check. Non-zero exit on failure |
| `VRD_RUN=<id> $V browser <args>` | agent-browser in the run's session |
| `VRD_RUN=<id> $V capture <feature> <label>` | Save screenshot, tree, text and origins |
| `VRD_RUN=<id> $V cleanup` | Stop the run, keep the evidence |
| `$V runs` | List runs with state on disk and whether their Vite still runs |
| `$D build` / `open [settings json]` / `shot <file>` / `click <x> <y>` / `quit` | Build this checkout's app, open it on demo data, take a voxl screenshot, click through voxl, quit it |
| `$D open-live <inventory> <settings json>` | Open the build on live data from that inventory, notifications and T3 sends off (see Live fleet run) |

Needs `agent-browser` (with its Chrome, `agent-browser install`), Node, pnpm, `curl`, `jq`,
`lsof`, `perl` and `git`. `launch` stops with an install hint when agent-browser is missing.

Keep the feature map honest as the UI changes: `/maintain-verification-skill`.
