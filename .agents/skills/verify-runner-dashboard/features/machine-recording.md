# Recording row

Each machine pane has a `Recording` section with three tiles. `Cirro` shows the screen
recorder's version on that machine, from the minute-by-minute machine check, with its commit SHA
at 12 characters on the line under it (#46). `Last recording` and `PR evidence` come from one
fleet-wide Slopalytics read each minute. A host links to Slopalytics with a `slopalytics` key in
the inventory. Data older than 2 hours, or never read, is greyed with a `Stale` pill and a note
that says which (#35). A failed read shows `Couldn't read Slopalytics` with the reason, and no
numbers.

## Sub-features

- `recording-cirro` shows Cirro's version and short SHA, `Not installed`, or `Unknown` with the
  connection's reason.
- `recording-evidence` shows the last recording attempt and the share of UI PRs with proof.
- `recording-stale` says whether the usage report is old or was never read.
- `recording-not-linked` tells how to link a host that has no `slopalytics` key.
- `recording-down` shows a failed Slopalytics read with the reason and no numbers.

## How to get to it (user POV)

- Choose a machine. `Recording` sits between `Event history` and `Machine diagnostics`.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.

- **Current, with proof.** Run `$V browser click '[data-nav="machine:ts:nStudio"]'` and
  `$V browser get text '[data-section="Recording"]'`. It has `Cirro`, `0.4.0`, `5ca1ab1e0ddb`,
  `Succeeded`, `80%` and `4 of 5 UI PRs with proof (1 unverified)`, and no `Stale`.
- **Never read.** On `[data-nav="machine:inv:dev-laptop"]` the section has `Not installed`,
  `Unknown`, `usage report never read` and `Stale: Slopalytics never read this machine's usage
  report.` It does not have `older than 2 hours`.
- **Old.** On `[data-nav="machine:ts:nMini"]` it has `Stale: this machine's usage report is
  older than 2 hours.`
- **Not linked.** On `[data-nav="machine:ts:nWin"]` it has `Not linked to Slopalytics.` and the
  reason `The machine is offline on the tailnet.` on the Cirro tile.
- **Proof.** `$V capture machine-recording studio` and `$V capture machine-recording dev-laptop`.

Desktop, live fleet: a reachable machine with Cirro shows its version and SHA. With no
`slopalytics_url` set, a linked host shows `Couldn't read Slopalytics` with `No Slopalytics URL
is set. Add slopalytics_url to the inventory (docs/FLEET.md).`, and both evidence tiles read
`Unknown`.

## Gotchas

- The fixture has no failed or pending Slopalytics read. See those only in the desktop app.
- Cirro shows a version only while the machine's latest read is current. A stale read shows the
  reason instead.
- There is no Settings control for the Slopalytics URL. It comes from the inventory or
  `config.json`.
