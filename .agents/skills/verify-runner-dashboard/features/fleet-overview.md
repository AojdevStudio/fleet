# Fleet overview

The fleet overview is the home page. It shows the fleet's size, a job board of running, waiting
and stuck jobs, the findings that need attention, active alerts, a table of machines, and the
central runner pools.

## Sub-features

- `overview-open` reaches the overview from each entry point.
- `overview-header` shows the title and the fleet's machine, runner and organization counts.
- `overview-jobs` shows the job board columns `Running now`, `Up next` and `Stuck`.
- `overview-attention` lists findings under `Needs attention`, each with a `Clear` button.
- `overview-machines` lists every machine in the `Machines` table, and a row opens its machine.

## How to get to it (user POV)

- Open the app. The overview is selected at start.
- Choose `Fleet overview` at the top of the sidebar.
- Choose `Fleet` in the breadcrumb from any other page.
- Press `Home` while focus is outside the sidebar filter.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The page shows the demo fixture (`acme-demo`, 6 machines, 11 runners).

- **Sidebar entry.** Choose another page, then `Fleet overview`. Run
  `$V browser click '[data-nav="queue"]'` and `$V browser click '[data-nav="overview"]'`. The
  breadcrumb reads `Fleet` › `Fleet overview` and the sidebar row
  `[aria-current="page"][data-nav]` is `overview`.
- **Breadcrumb entry.** Open a machine and choose `Fleet`. Run
  `$V browser click '[data-nav="machine:ts:nStudio"]'` and
  `$V browser click '[aria-label="Breadcrumb"] button'`. The overview heading shows again.
- **Keyboard entry.** Open the queue and press `Home`. Run `$V browser click '[data-nav="queue"]'`
  and `$V browser press Home`. `$V browser get attr '[aria-current="page"][data-nav]' data-nav`
  prints `overview`.
- **Header.** Read the pane. Run `$V browser snapshot -c -s main`. It has
  `heading "Fleet overview"` and the text `6 machines · 11 runners · acme-demo`.
- **Job board.** Run `$V browser get text '[role=region][aria-label="Running now"]'`. It names
  `CI · test-unit`, `Release · build (macOS)` and `CI · test / linux`. The `Up next` region names
  `CI · integration` and `CI · ui-tests`. The `Stuck` region names `Dependabot`,
  `migrate-check`, `train-small` and `package (windows)`.
- **Needs attention.** The pane has `heading "Needs attention"` with rows for
  `build-linux-01 couldn't be checked` and `mac-mini-03 couldn't be checked`, each with a
  `Clear` button.
- **Machine table.** The `Machines` section has one row per machine: `build-linux-01`,
  `dev-laptop`, `mac-mini-02`, `mac-mini-03`, `studio`, `win-builder`. Choose the `studio` row.
  Run `$V browser scrollintoview 'main table button[title^="studio"]'` and
  `$V browser click 'main table button[title^="studio"]'`. The breadcrumb reads `Fleet` › `studio`.
- **Proof.** Go back to the overview, then capture it. Run
  `$V browser click '[data-nav="overview"]'` and `$V capture fleet-overview overview`. The tree
  and text show the heading, the counts and the three job board columns.

## Gotchas

- `Clear` on a finding fails in the preview and shows `"clear_issue" is only available in the
  desktop app` under the row. That is expected. Clearing needs the desktop app, so report it
  unproven.
- Elapsed times (`3:05`, `47:12`, `6m`) depend on when the page loaded. Assert names and
  counts, not times.
- `Check now` is disabled in the preview. It needs the desktop app with live data.
- Every `Open <job> on GitHub` button opens github.com. Never choose one.
- `Home` does nothing while the sidebar filter has focus. Blur it first (`Escape`).
