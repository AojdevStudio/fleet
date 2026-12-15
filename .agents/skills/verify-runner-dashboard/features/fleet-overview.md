# Fleet overview

The fleet overview is the home page. It runs in the order an operator works: first what to fix
(findings under `Needs attention`, active alerts), then what to watch (the job board of running,
waiting and stuck jobs), then what to check (one table per host kind: `Machines`, then `Nodes`, `VPS`, `Storage` and
`Runner VMs` when the fleet has hosts of that kind). `Central pools` follows the runner VMs,
folded. Reference sections come last and start folded: `Not linked to a machine`,
`Event history` and `Runner checks`.
A folded section shows a one-line summary beside its heading, and choosing the heading opens it.

## Sub-features

- `overview-open` reaches the overview from each entry point.
- `overview-header` shows the title, the fleet's host counts per kind, runner and organization
  counts, and
  the source line (see [source health](./source-health.md)).
- `overview-jobs` shows the job board columns `Running now`, `Up next` and `Stuck`.
- `overview-attention` lists findings under `Needs attention`, each with its action text,
  `Fix in T3 Code` and `Clear`, and the open alerts under `Active alerts` (see
  [alerts and Needs attention](./alerts-and-attention.md)).
- `overview-machines` lists each host in its kind's table, whose first column names the kind
  (`Machine`, `Node`, `VPS`, `Storage`, `Runner VM`), and a row opens its host. Only the first
  table carries the `Working / Idle / Offline / Unknown` legend.
- `overview-fold` opens a folded reference section from its heading and remembers it.
- `overview-notes` folds the job board's notes under `About these jobs`, and cleared findings
  under `Cleared`.

## How to get to it (user POV)

- Open the app. The overview is selected at start.
- Choose `Fleet overview` at the top of the sidebar.
- Choose `Fleet` in the breadcrumb from any other page.
- Press `Home` while focus is outside the sidebar filter.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The page shows the demo fixture (`acme-demo`, 10 hosts, 11 runners).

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
  `heading "Fleet overview"` and the text
  `6 machines, 1 node, 1 VPS, 1 storage, 1 runner VM, 11 CI runners · acme-demo`.
- **Job board.** Run `$V browser get text '[role=region][aria-label="Running now"]'`. It names
  `CI · test-unit`, `Release · build (macOS)` and `CI · test / linux`. The `Up next` region names
  `CI · integration` and `CI · ui-tests`. The `Stuck` region names `Dependabot`,
  `migrate-check`, `train-small` and `package (windows)`.
- **Needs attention.** The pane has `heading "Needs attention"` with count `4` and rows for
  `build-linux-01 couldn't be checked`, `mac-mini-02: runner plan needs attention`,
  `mac-mini-03 couldn't be checked` and `studio: runner plan needs attention`, each with its
  action text, `Fix in T3 Code` and `Clear`. Below it, `Active alerts` `1` shows `mac-mini-02`
  `Low disk space` with `Free space on /, or grow the disk.`, and a folded `Cleared 1` holds
  `win-builder couldn't be checked` with `Bring back`. The recipes for these rows are in
  [alerts and Needs attention](./alerts-and-attention.md).
- **About these jobs.** Under the job board, run
  `$V browser click '[aria-label="Jobs"] details > summary'`. The text then has
  `1 queued job matches no self-hosted runner and is not shown.` and the note that starts
  `Prioritize adds the fleet-priority label`.
- **Host tables.** The `Machines` section has one row per machine: `build-linux-01`,
  `dev-laptop`, `mac-mini-02`, `mac-mini-03`, `studio`, `win-builder`. `Nodes` has `pve-01`,
  `VPS` has `dev-box`, `Storage` has `storage-01` and `Runner VMs` has `ci-vm-01`, in that order,
  with `Central pools` right after. Choose the `studio` row.
  Run `$V browser scrollintoview 'main table button[title^="studio"]'` and
  `$V browser click 'main table button[title^="studio"]'`. The breadcrumb reads `Fleet` › `studio`.
- **Folded sections.** Read the pane before opening anything. `Central pools` shows
  `· 2 busy · 2 free`, `Not linked to a machine` shows
  `· GitHub lists these, but no machine or pool place has them`, `Event history` shows
  `· Latest: Low disk space on mac-mini-02, …` and `Runner checks` shows `· Not run yet`. Open
  one with `$V browser click '[data-section="Central pools"] button[aria-expanded]'`. Use this
  handle, because the sidebar has its own `Central pools` row. The pool table and the
  `ci-kvm-1` and `ci-linux-1` place rows show, and the button has `aria-expanded="true"`. Open a
  machine, then come back to the overview: `Central pools` is still open. The place headings
  read `ci-kvm-1 · kvm on ci-linux · central-linux-kvm` (see [pool places](./pool-places.md)).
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
