# Fix in T3 Code

Every open finding and alert has a `Fix in T3 Code` button. One click builds a brief (the
finding, what Fleet says to do, the machine, the runner, where the data comes from and a safety
note) and starts a T3 Code thread with it at once. There is no confirm step. While it runs the
button reads `Sending…`. Then the row shows `Sent to T3.` with the thread ID and `Open in T3`, or
the error with `Try again` and `Copy brief`. The brief is readable from `Copy brief`. Settings
has a `Default T3 project` field for findings that name no repository.

## Sub-features

- `t3-brief` builds the brief from the finding and its machine.
- `t3-send` starts a thread from live data in the desktop app.
- `t3-refuse` refuses in the preview and with demo data, and offers `Copy brief`.
- `t3-shared-state` shows one send state per finding on every page that lists it.

## How to get to it (user POV)

- Choose `Fix in T3 Code` on a row under `Needs attention` or `Active alerts` on the runner overview.
- Choose it on a machine's `Needs attention` row or `Monitoring` alert.
- Choose it on a connection, inventory or history-storage callout.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- Never drive this button in a desktop app that has live data and a working `t3`: the click
  starts a real thread. See Gotchas for the safe desktop path.

- **Refusal in the preview.** Run `$V browser click '[data-nav="runners"]'` and
  `$V browser click '[data-section="Active alerts"] button[title^="Start a T3 Code thread"]'`.
  Then `$V browser get text '[data-section="Active alerts"]'` has `Fleet starts T3 Code threads
  only from live data in the desktop app. Copy the brief instead.`, `Try again` and
  `Copy brief`.
- **The brief.** Run
  `$V browser get attr '[data-section="Active alerts"] [aria-label="Copy brief"]' title`. It
  prints the brief: `Fleet, the runner dashboard, flagged this: mac-mini-02: low disk space`,
  `## Finding`, `## What Fleet says to do` with `Free space on /, or grow the disk.`,
  `## Machine` with `- Name: mac-mini-02`, `## Where this comes from` and `## Safety`. It ends
  with `Click to copy`.
- **Shared state.** Run `$V browser click '[data-nav="machine:ts:nMini"]'`. The same alert under
  `[data-section="Monitoring"]` already shows the refusal.
- **Proof.** `$V capture fix-in-t3 alert-brief` after the refusal, and save the brief text from
  the `get attr` call beside it.

## Gotchas

- The runner overview has five `Fix in T3 Code` buttons. `find text "Fix in T3 Code"` hits the first
  `Needs attention` row. Scope by `data-section`.
- A headless clipboard may fail on `Copy brief` ("Couldn't copy…"). Read its `title` instead.
- The brief's `Fleet sent this brief at …` line changes on every click. Don't compare it.
- Desktop with live data: open it with `$D open-live` (see `SKILL.md`, Live fleet run), which
  sets `RUNNER_DASHBOARD_T3` to no program. The send then stops before it picks a project or
  runs anything, with `The T3 Code command line tool (t3) isn't installed. Copy the brief and
  start the thread yourself.`, and `Copy brief` copies the exact brief a real send would use.
  Read it with `pbpaste`. That is the only safe way to see the live brief.
- Stuck jobs use a separate `Send to T3` button (see [queued jobs](./queued-jobs.md)).
