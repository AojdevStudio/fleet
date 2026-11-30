---
name: verify-runner-dashboard
description: Launch Runner Dashboard's React UI in an isolated browser preview (Vite + the demo fleet fixture), drive it with agent-browser, and save screenshot, accessibility-tree and text proof. Use to prove a UI change works end to end (sidebar, fleet overview, machine and runner panes, queued jobs, Add machine) without touching the desktop app, real machines or GitHub.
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

- **The desktop app** (`pnpm tauri dev`, `/Applications/Runner Dashboard.app`). A second copy
  shares `~/Library/Application Support/dev.runnerdashboard.app` (settings, history, cleared
  issues) with the user's copy, polls the real tailnet and GitHub, and can run fleet changes.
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
| `[data-nav="<selection id>"]` | Every sidebar row: `overview`, `queue`, `moving`, `retiring`, `add-machine`, `machine:<machine id>`, `runner:<runner key>` |
| `aria-label` | `Fleet navigation`, `Overview`, `Machines and runners`, `Breadcrumb`, `Clear filter`, `Settings`, `Jobs`, `Collapse <machine>` / `Expand <machine>` |
| `[role=region][aria-label="<column>"]` | Job board columns `Running now`, `Up next`, `Stuck` |
| `aria-current="page"` | The selected sidebar row and the last breadcrumb |
| Headings | Pane title (`h1`) and its sections (`h2`), read from `snapshot -s main` |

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

## Model

`model/VerifyRuns.tla` models concurrent launches picking ports, and their cleanup.
It includes reclaiming a stale reservation, which is one atomic step because of the port lock.
`VerifyRuns.cfg` must hold: every ready run is the only listener on its port.
`VerifyRunsPortRace.cfg` must fail: without the reservation and the owner check, two runs report
ready on one port. Check both with everystate 0.4.3, the version `pr-kit` pins:

```sh
cd .agents/skills/verify-runner-dashboard/model
everystate -config VerifyRuns.cfg VerifyRuns.tla           # exit 0
everystate -config VerifyRunsPortRace.cfg VerifyRuns.tla   # exit 12, NoSharedPort violated
```

## Helpers

| Command | Does |
| --- | --- |
| `$V launch` | Start a run. Prints `VRD_RUN`, URL, session and evidence folder |
| `VRD_RUN=<id> $V doctor` | Read-only health check. Non-zero exit on failure |
| `VRD_RUN=<id> $V browser <args>` | agent-browser in the run's session |
| `VRD_RUN=<id> $V capture <feature> <label>` | Save screenshot, tree, text and origins |
| `VRD_RUN=<id> $V cleanup` | Stop the run, keep the evidence |
| `$V runs` | List runs with state on disk and whether their Vite still runs |

Needs `agent-browser` (with its Chrome, `agent-browser install`), Node, pnpm, `curl`, `lsof`,
`perl` and `git`. `launch` stops with an install hint when agent-browser is missing.

Keep the feature map honest as the UI changes: `/maintain-verification-skill`.
