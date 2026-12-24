# Machine and runner panes

A machine's pane shows its changes, findings, monitoring, event history, recording, diagnostics,
runners, inventory details and runner checks. A runner's pane shows whether it is installed, connected
to GitHub and doing work, its current job, how it compares with the inventory, and its labels.
The breadcrumb links a runner back to its machine and the fleet.

## Sub-features

- `machine-open` opens a machine's pane with its name as the heading.
- `machine-sections` shows the sections `Changes`, `Needs attention`, `Monitoring`,
  `Event history`, `Recording`, `Machine diagnostics`, `Runners`, `Details` and `Runner checks`.
  `Recording`, the `Tailnet` tile and the alerts have their own files:
  [machine recording](./machine-recording.md), [tailnet matching](./tailnet-matching.md) and
  [alerts and Needs attention](./alerts-and-attention.md).
- `machine-history` lists observed events in `Event history`.
- `runner-open` opens a runner's pane with the machine in the breadcrumb.
- `runner-state` shows installed, connected and doing-work facts, and the current job.
- `runner-inventory` shows the inventory role, host and sync state under `State`, and the
  `Labels` section.
- `pane-breadcrumb` returns from a runner to its machine.
- `pool-runner` shows a pool runner's place instead of a machine (see
  [pool places](./pool-places.md)).

## How to get to it (user POV)

- Choose a machine row in the sidebar, or a runner row once its machine is unfolded with the
  chevron beside it.
- Choose a machine row in the runner overview's `Machines` table.
- Choose a job card on the runner overview's job board, which opens the runner doing it.
- Choose the machine name in a runner's breadcrumb.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- Machine `studio` (`machine:ts:nStudio`) has runners `studio-1` (working), `studio-2` and
  `Studio-Old-2` in the fixture.

- **Open a machine.** Run `$V browser click '[data-nav="machine:ts:nStudio"]'`. The breadcrumb
  reads `Fleet` › `studio`, and `$V browser snapshot -c -s main` has `heading "studio"` and the
  nine section headings in the order listed above.
- **Event history.** Run `$V browser get text main`. The `Event history` section lists
  `Runner service changed` with `studio-1: inactive → running.` and `Reboot observed`.
- **Open a runner.** Machines start folded, so unfold `studio` first. Run
  `$V browser click '[aria-label="Expand studio"]'`, then
  `$V browser click '[data-nav="runner:gh:acme-demo:101"]'`. The
  breadcrumb reads `Fleet` › `studio` › `studio-1`. The pane text shows `Working`,
  `Installed` `Yes`, `Connected to GitHub` `Yes`, `Doing work` `Running job`, and the job
  `build (macOS)` in `acme-demo/ios-app`.
- **Inventory comparison.** In the same pane, the `State` section reads `In the inventory`,
  host `studio`, state `In sync`. The snapshot has `heading "Labels"`.
- **From a job card.** Choose `Runner overview`, then the `Release · build (macOS)` card. Run
  `$V browser click '[data-nav="runners"]'` and
  `$V browser find text "Release · build (macOS)" click`. The breadcrumb reads `Fleet` › `studio`
  › `studio-1`.
- **Back to the machine.** Choose `studio` in the breadcrumb. Run
  `$V browser click '[aria-label="Breadcrumb"] li:nth-child(2) button'`. The breadcrumb reads
  `Fleet` › `studio`.
- **Proof.** Capture both panes. Run `$V capture machine-and-runner-panes machine-studio` on the
  machine pane and `$V capture machine-and-runner-panes runner-studio-1` on the runner pane.

## Gotchas

- `Check now`, `Run checks` and every change review are disabled or fail in the preview, and
  `Edit…` does not show there. Prove them with tests, or report them unproven.
- The runner pane has an `Open on GitHub` button. It opens github.com. Never choose it.
- Two sidebar rows read `win-builder`: the machine and its runner. Select by `data-nav`, not by
  text.
- Event times are relative to page load. Assert event titles and details, not times.
