# Sidebar navigation

The sidebar lists the overview pages, then every machine with its runners nested under it, then
the pool runners, the runners not linked to a machine, and Add machine. A user selects a row to
open it, filters the list by name, label or job, moves with the arrow keys, and collapses
machines and groups.

## Sub-features

- `nav-select` opens the page for the chosen row and marks that row as current.
- `nav-filter-match` narrows the list to machines and runners that match the filter text.
- `nav-filter-empty` says that nothing matches.
- `nav-filter-clear` restores the full list from `Clear filter` or `Escape`.
- `nav-keys` moves the selection with `ArrowDown`, `ArrowUp`, `ArrowLeft`, `ArrowRight` and `Home`.
- `nav-collapse` hides and shows a machine's runners.
- `nav-groups` opens the `Pool runners` and `Not linked to a machine` groups.

## How to get to it (user POV)

- Choose any row in the sidebar.
- Type in the `Filter` field above the machine list.
- Press arrow keys or `Home` while focus is outside the filter.
- Choose the chevron beside a machine, or a group heading.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- Every machine is expanded and both runner groups are closed (the state after launch).

- **Select a row.** Choose `win-builder`. Run `$V browser click '[data-nav="machine:ts:nWin"]'`.
  `$V browser get attr '[aria-current="page"][data-nav]' data-nav` prints `machine:ts:nWin` and
  the breadcrumb reads `Fleet` › `win-builder`.
- **Filter match.** Type `win`. Run `$V browser fill 'input[placeholder="Filter"]' 'win'`.
  `$V browser get text '[aria-label="Machines and runners"]'` shows `MACHINES` `1` and only the
  `win-builder` machine and runner.
- **Filter by runner label.** Type `gpu`. Run `$V browser fill 'input[placeholder="Filter"]' 'gpu'`.
  The list shows `MACHINES` `0` and the group `NOT LINKED TO A MACHINE` with `cloud-gpu-1`.
- **Filter empty.** Type `zzzz`. Run `$V browser fill 'input[placeholder="Filter"]' 'zzzz'`. The
  list reads `No machines or runners match “zzzz”.`
- **Clear with the button.** Run `$V browser click '[aria-label="Clear filter"]'`.
  `$V browser get value 'input[placeholder="Filter"]'` prints an empty line and all 6 machines
  are back.
- **Clear with Escape.** Type `win`, then press `Escape`. Run
  `$V browser fill 'input[placeholder="Filter"]' 'win'` and `$V browser press Escape`. The filter
  is empty and loses focus.
- **Keyboard.** Choose `Fleet overview`, then press `ArrowDown` twice and `Home`. Run
  `$V browser click '[data-nav="overview"]'`, `$V browser press ArrowDown`,
  `$V browser press ArrowDown` and `$V browser press Home`, reading
  `[aria-current="page"][data-nav]` after each. It prints `queue`, `moving`, then `overview`.
- **Collapse a machine.** Run `$V browser click '[aria-label="Collapse studio"]'`.
  `$V browser get count '[data-nav^="runner:gh:acme-demo:10"]'` prints `0`. Run
  `$V browser click '[aria-label="Expand studio"]'` and the count is `2` again (`studio-1`,
  `studio-2`).
- **Open a group.** Run `$V browser find text "Pool runners" click`.
  `$V browser snapshot -c -s '[aria-label="Machines and runners"]'` shows
  `runner-up-ci-kvm-1-…` and `runner-up-ci-linux-1-…` rows (`data-nav` `runner:gh:acme-demo:601`
  and `runner:gh:acme-demo:602`).
- **Proof.** Capture the filtered list and the cleared list. Run
  `$V capture sidebar-navigation filter-win` after the filter match and
  `$V capture sidebar-navigation filter-cleared` after clearing.

## Gotchas

- Arrow keys and `Home` do nothing while the filter or another text field has focus.
- While the filter has text, every machine and group shows expanded, whatever its collapsed
  state. Collapse and group toggles do nothing until the filter is empty.
- Group headings are uppercase only by CSS. `find text` matches the DOM text (`Pool runners`),
  while the accessibility tree shows `POOL RUNNERS 2`.
- `Studio-Old-2` has key `runner:gh:acme-demo:90`, so a `runner:gh:acme-demo:10` prefix counts
  only `studio-1` and `studio-2`.
- A reload resets the selection, the filter and open groups, but a collapsed machine stays
  collapsed. Do not use a reload as part of a journey, and expand `studio` again after the
  collapse step.
