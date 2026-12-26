# Alerts and Needs attention

Problems the app finds show as rows that say what is wrong and what to do about it. `Needs
attention` lists findings (a machine that couldn't be checked, a runner plan that needs work).
`Active alerts` lists monitoring alerts (offline for three minutes, under 10% free disk). Each
row shows its title, its detail, its action text, `Fix in T3 Code` and `Clear`. A row with a place
to go is itself a button that opens the machine, the runner or Settings. Cleared rows move under a
folded `Cleared N` with `Bring back`. A machine's pane shows its own findings under `Needs
attention` and its alerts inside `Monitoring`.

## Sub-features

- `attention-rows` lists each finding with its title, detail and action text.
- `attention-open` opens the machine or runner a finding is about.
- `alerts-active` lists open alerts with detail, action text and `First observed`.
- `alerts-machine` shows a machine's alerts inside its `Monitoring` section.
- `attention-cleared` folds cleared findings under `Cleared N` with `Bring back`.
- `attention-action-text` never names a retired `bin/fleet` command (#44).

## How to get to it (user POV)

- Open the app. `Needs attention` and `Active alerts` are the first sections of the runner overview.
- Choose a machine in the sidebar. Its pane has `Needs attention` and `Monitoring`.
- On a desktop with notifications on, a notification about an alert names the machine to open.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The fixture has 5 open findings, one of them for the `central-linux` pool, 1 cleared finding and 1 low-disk alert on `mac-mini-02`.

- **Rows and action text.** Run `$V browser click '[data-nav="runners"]'` and
  `$V browser get text '[data-section="Needs attention"]'`. It lists:
  - `build-linux-01 couldn't be checked` with `Check that the machine is on and its SSH server is
    running.`
  - `mac-mini-02: runner plan needs attention` with `mini-02: Add and remove the listed labels on
    the runner in GitHub's runner settings, or change the labels in the inventory.`
  - `mac-mini-03 couldn't be checked` with `Add this Mac's SSH key to the machine, or read its
    health another way.`
  - `studio: runner plan needs attention` with text that starts `Studio-Old-2: Retire is turned
    off until the desired-state rewrite.`

  Each row has `Fix in T3 Code` and `Clear`. The text has no `bin/fleet`.
- **Active alerts.** Run `$V browser get text '[data-section="Active alerts"]'`. It shows
  `mac-mini-02`, `Low disk space`, `/: 5.7% free (14.0 GB of 245.0 GB).`, `Free space on /, or
  grow the disk.`, `First observed` and the two buttons.
- **Open from a row.** Run `$V browser find text "studio: runner plan needs attention" click`.
  The breadcrumb reads `Fleet` › `studio`, and the pane's `Needs attention` holds that one row.
- **Machine alert.** Run `$V browser click '[data-nav="machine:ts:nMini"]'` and
  `$V browser get text '[data-section="Monitoring"]'`. The low-disk alert shows with the same
  detail and action text.
- **Cleared.** On the runner overview, run `$V browser click 'main details > summary'` (the first
  fold on the page is `Cleared 1`). It shows `win-builder couldn't be checked` with `Host
  unreachable.` and `Bring back`.
- **Proof.** `$V capture alerts-and-attention overview` on the runner overview,
  `$V capture alerts-and-attention machine-mini` on `mac-mini-02` and
  `$V capture alerts-and-attention cleared-open` after opening `Cleared`.

Desktop, live fleet (see `SKILL.md`, Live fleet run): a machine that is off the tailnet for
three minutes gets an `Offline` alert, and a reachable machine with an SSH problem gets a
`couldn't be checked` finding whose action text names the SSH path it uses (a jump host when
the inventory has one).

## Gotchas

- `Clear` and `Bring back` fail in the preview, with `"clear_issue" is only available in the
  desktop app` and `"restore_issue" is only available in the desktop app`. Report clearing unproven there.
- Queue findings (stuck jobs) and storage or operation errors are not in this list. They show on
  the job board and in their own callouts.
- A runner whose service is stopped shows its warning on its runner row, not again in the
  machine's diagnostics finding (#42).
- A short SSH blip writes no event and raises nothing (#43). Only three minutes of failed reads
  count.
