# Pool places

The pool coordinator, runner-up, runs one-job runners in places. A place (such as `ci-kvm-1`) is
a slot of one provider (kvm, docker or tart) on a machine, serving one or more pools. The
overview's `Central pools` section has the pool table and one heading per place that has
runners, such as `ci-kvm-1 · kvm on ci-linux · central-linux-kvm`. A place whose machine is in
the inventory links to it: its machine name is a button that opens that machine. A pool runner's
pane says which place runs it, links the place's machine, lists the place's pools beside
GitHub's labels, and says runner-up runs it for one job (#41, #46). GitHub runners whose place
the coordinator did not report are under `Not linked to a machine`.

## Sub-features

- `pools-table` shows each pool's places and free, busy, unavailable, waiting and starting
  counts.
- `pools-places` shows a heading per place with runners, and its runners.
- `pools-link` makes a linked place's machine a button that opens it.
- `pools-runner` shows a pool runner's place, machine, pools and one-job note.
- `pools-unlinked` lists GitHub runners no machine or place has.

## How to get to it (user POV)

- On the runner overview, open `Central pools` or `Not linked to a machine`.
- In the sidebar, open `Runners` › `Central pools` and choose a place row.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The fixture's coordinator is `mac-mini-03`. Places `ci-kvm-1` and `ci-linux-1` have runners
  and no linked machine. `mac-1` and `mac-2` link to `mac-mini-03` but have no runners, so the
  preview never shows a linked place's machine button.

- **Pool table.** Run `$V browser click '[data-section="Central pools"] button[aria-expanded]'`
  and `$V browser get text '[data-section="Central pools"]'`. It has `central-linux`,
  `central-linux-kvm`, `central-macos`, `ci-kvm-1 · kvm on ci-linux · central-linux-kvm` and
  `5 places`. `ci-linux-2` is not shown.
- **Pool runner.** In the sidebar, open `Central pools` (`[aria-label="Runners"] > div >
  button[aria-expanded]`, the first one), then run
  `$V browser click '[data-nav="runner:gh:acme-demo:602"]'`. The breadcrumb reads `Fleet` › the
  runner's name, with no machine. The pane text has `Place ci-kvm-1: no fleet machine`,
  `runner-up runs it in a place, so no SSH read covers it.`, and the `Labels` section reads
  `place pools vs GitHub` with `pools as of`. `Ephemeral` reads `One job per runner
  (runner-up)` only when GitHub doesn't say. In the fixture GitHub says `No`.
- **Unlinked.** Go back to the runner overview with `$V browser click '[data-nav="runners"]'`, then
  open `[data-section="Not linked to a machine"] button[aria-expanded]`. It lists
  `cloud-gpu-1`.
- **Proof.** `$V capture pool-places central-pools` and `$V capture pool-places runner-602`.

Desktop, live fleet: with a `[runner_up]` coordinator in the inventory and a place whose runner
is in the fleet view (its repository is scanned) and that runs on an inventory machine, the place
heading's machine name is a button titled `Open <machine>`, and the pool runner's
`Installed` tile reads `On <machine>, one job`. Choosing the name opens that machine. Places that
have no runners in the scanned repositories show only in the table, so check the links in
`GET /v1/pools`: each place has `machineId`, set when the place runs on an inventory machine
(the coordinator's own places link to the coordinator host).

## Gotchas

- `Central pools` is also a sidebar row. Use the `data-section` handle for the runner overview section.
- A place links only from the coordinator's current read. When the pools read fails, the runner
  says `pools read failed`, not that it has no machine.
- A place is shown only while it has runners. An idle linked place appears only in the table.
