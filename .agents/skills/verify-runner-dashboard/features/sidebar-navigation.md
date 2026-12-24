# Sidebar navigation

The sidebar groups the fleet by host kind, each row with an icon. `Fleet` holds the
overview, load balancing and projects. `CI` holds the runner overview and the queued jobs, with `Moving to central` and `Retiring` folded under `Rollout`. `Machines`, `Nodes`, `VPS`
and `Storage` each hold the inventory hosts of that kind, with their runners folded under them.
A kind with no hosts has no group, except `Machines`, which says so when the inventory is empty.
`Runners` holds the runner VMs (hosts of kind `runner`), then, after a thin line, the pool
runners under `Central pools` (each shown by its place name) and the rest under
`Not linked to a machine`. `Add host` sits last, below a line, outside every group. A user
selects a row to open it, filters the list by name, kind, label or job, moves with the arrow
keys, and unfolds machines and groups.

## Sub-features

- `nav-select` opens the page for the chosen row and marks that row as current.
- `nav-filter-match` narrows the list to hosts and runners that match the filter text, including
  a kind name such as `vps` or `storage`.
- `nav-filter-empty` says that nothing matches.
- `nav-filter-clear` restores the full list from `Clear filter` or `Escape`.
- `nav-keys` moves the selection with `ArrowDown`, `ArrowUp`, `ArrowLeft`, `ArrowRight` and `Home`.
- `nav-collapse` hides and shows a machine's runners.
- `nav-groups` opens `Rollout`, `Central pools` and `Not linked to a machine`, and folds each kind
  group and `Runners`.

## How to get to it (user POV)

- Choose any row in the sidebar.
- Type in the `Filter` field above the machine list.
- Press arrow keys or `Home` while focus is outside the filter.
- Choose the chevron beside a machine (it shows on hover), a folding row, or a group heading.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- Every machine is folded, and the `Machines`, `Nodes`, `VPS`, `Storage` and `Runners` groups are
  open (the state after launch).

- **Select a row.** Choose `win-builder`. Run `$V browser click '[data-nav="machine:ts:nWin"]'`.
  `$V browser get attr '[aria-current="page"][data-nav]' data-nav` prints `machine:ts:nWin` and
  the breadcrumb reads `Fleet` › `win-builder`.
- **Filter match.** Type `win`. Run `$V browser fill 'input[placeholder="Filter"]' 'win'`.
  `$V browser get text '[aria-label="Machines and runners"]'` shows `MACHINES` `1` and only the
  `win-builder` machine and runner. No other kind's group shows.
- **Filter by kind.** Type `vps`. Run `$V browser fill 'input[placeholder="Filter"]' 'vps'`. The
  list shows only `VPS` `1` with `dev-box`.
- **Filter by runner label.** Type `gpu`. Run `$V browser fill 'input[placeholder="Filter"]' 'gpu'`.
  The list shows only `RUNNERS` (no host count) and `Not linked to a machine` `1` with `cloud-gpu-1`.
- **Filter empty.** Type `zzzz`. Run `$V browser fill 'input[placeholder="Filter"]' 'zzzz'`. The
  list reads `No hosts or runners match “zzzz”.`
- **Clear with the button.** Run `$V browser click '[aria-label="Clear filter"]'`.
  `$V browser get value 'input[placeholder="Filter"]'` prints an empty line and all 10 hosts
  are back.
- **Clear with Escape.** Type `win`, then press `Escape`. Run
  `$V browser fill 'input[placeholder="Filter"]' 'win'` and `$V browser press Escape`. The filter
  is empty and loses focus.
- **Keyboard.** Choose `Overview`, then press `ArrowDown` five times and `Home`. Run
  `$V browser click '[data-nav="overview"]'`, `$V browser press ArrowDown` five times and
  `$V browser press Home`, reading `[aria-current="page"][data-nav]` after each. It prints
  `load-balancing`, `projects`, `runners`, `queue`, `machine:ts:nLinux`, then `overview`. Folded rows are skipped: `Rollout` is closed, so `moving` is not on the way.
- **Unfold a machine.** Run `$V browser click '[aria-label="Expand studio"]'`.
  `$V browser get count '[data-nav^="runner:gh:acme-demo:10"]'` prints `2` (`studio-1`,
  `studio-2`). Run `$V browser click '[aria-label="Collapse studio"]'` and the count is `0` again.
- **Open a group.** Run `$V browser click '[aria-label="Runners"] > div > button[aria-expanded]'`
  (the first one is `Central pools`; the runner overview has a section of the same name).
  `$V browser snapshot -c -s '[aria-label="Machines and runners"]'` shows the `ci-kvm-1` and
  `ci-linux-1` rows (`data-nav` `runner:gh:acme-demo:602` and `runner:gh:acme-demo:601`).
- **Fold with the keys.** Choose `build-linux-01` and press `ArrowRight`. Run
  `$V browser click '[data-nav="machine:ts:nLinux"]'` and `$V browser press ArrowRight`.
  `$V browser get count '[data-nav="runner:gh:acme-demo:301"]'` prints `1`. Press `ArrowDown`
  and the current row is `runner:gh:acme-demo:301`. Press `ArrowLeft` and it is
  `machine:ts:nLinux` again. Press `ArrowLeft` once more and the runner row is gone.
- **Open from a page.** Choose a job's runner on the runner overview, for example the `mini-02` job.
  The sidebar opens what holds it: the group for the host's kind and the runner's machine, or
  `Runners` and then `Central pools` or `Not linked to a machine` for those runners. The runner
  row is current.
- **Proof.** Capture the filtered list and the cleared list. Run
  `$V capture sidebar-navigation filter-win` after the filter match and
  `$V capture sidebar-navigation filter-cleared` after clearing.

## Gotchas

- Arrow keys and `Home` do nothing while the filter or another text field has focus, or while a
  job board column has focus.
- While the filter has text, every machine and group shows expanded, whatever its collapsed
  state. Collapse and group toggles do nothing until the filter is empty.
- Group headings are uppercase only by CSS. `find text` matches the DOM text (`Machines`),
  while `get text` and the screen show `MACHINES`.
- `Studio-Old-2` has key `runner:gh:acme-demo:90`, so a `runner:gh:acme-demo:10` prefix counts
  only `studio-1` and `studio-2`.
- A reload resets the selection and the filter, but unfolded machines and open groups stay as
  they are. Do not use a reload as part of a journey.
