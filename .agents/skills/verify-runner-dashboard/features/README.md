# Runner Dashboard verification map

This directory is the maintained source for verifying the user-facing behavior of Runner
Dashboard's UI. Read this index before driving the app, then use the matching feature file as
the recipe. The harness is `verify.sh` in this skill's `scripts/` folder, called `$V` below
(`V=.agents/skills/verify-runner-dashboard/scripts/verify.sh`, run from the repository root).

## Baseline preconditions

- Start a run with `$V launch` and keep the `VRD_RUN` it prints. Every later command gets it:
  `VRD_RUN=<id> $V ...`.
- `VRD_RUN=<id> $V doctor` passes every line. It confirms this run's Vite, port, browser session
  and demo data.
- The page shows the committed demo fixture, `src/fixtures/demo-fleet.json`: organization
  `acme-demo`, 6 machines, 11 runners, 6 queued jobs, 2 tailnet devices offered by Add machine.
  When a change edits Rust view code, regenerate the fixture first (see `SKILL.md`).
- The Fleet overview is selected, the sidebar filter is empty, every machine is expanded and
  both runner groups are closed. `$V launch` starts there. To get back:
  1. Clear the filter, then press `Home` with focus outside the filter.
  2. Expand any collapsed machine with `$V browser click '[aria-label="Expand <machine>"]'`, for
     example `Expand studio`.
  3. Close the open runner groups. Run
     `$V browser get count '[aria-label="Machines and runners"] button[aria-expanded="true"]:not([aria-label])'`.
     While it prints more than `0`, run
     `$V browser click '[aria-label="Machines and runners"] button[aria-expanded="true"]:not([aria-label])'`,
     which closes the first open group. With both groups closed, the row above `Add machine` is
     the `win-builder` runner.
- Never drive an instance this run did not start, and never the user's preview on port 5487.

## Driving conventions

- Run browser actions through `VRD_RUN=<id> $V browser <agent-browser args>`.
- Prefer the stable handles in `SKILL.md`: `data-nav` row IDs, `aria-label`s, region names and
  headings. Use `find text "<text>" click` only for controls without one.
- Treat every command as literal. Keep quoted selectors and names unchanged.
- Read the result after each action: the breadcrumb, the row with `aria-current="page"`, the
  pane's headings, or the pane text.
- Selection, filter and open groups live in the page only, so a reload resets them. Collapsed
  machines are saved in the browser's local storage for this run's origin and stay collapsed
  after a reload. Expand them by hand, or launch a new run, to return to the baseline.
- Never choose a control that opens GitHub (`Open on GitHub`, `Open <job> on GitHub`). It opens
  a real github.com page.

## Proof and skip reporting

- Capture the user action and the resulting state with
  `VRD_RUN=<id> $V capture <feature-id> <label>`, not only the final screen.
- UI proof is the screenshot, the accessibility tree and the pane text that `capture` writes.
- Each `<label>.hosts.txt` lists only `http://127.0.0.1:<port>`. Any other origin fails the proof.
- Record the feature ID and entry point in the capture label, for example
  `sidebar-filter-typed`.
- Report an unreachable path with the attempted command and the unmet precondition.
- Do not report a skipped entry point as verified through a different path.
- Behavior that needs the desktop app (live data, Check now, Run checks, changes, Settings
  edits, the local API) is out of reach here. Report it as unproven, never as passed.

## Feature entry contract

Each feature file starts with an H1 title and one paragraph describing the user-visible
behavior. It then uses exactly four H2 sections in this order.

1. `Sub-features` lists short IDs with one line for each behavior.
2. `How to get to it (user POV)` lists every user entry point.
3. `Driving it with verify.sh` starts with `Preconditions:` and uses labeled bullets that pair
   each user action with an exact command and observable result.
4. `Gotchas` lists traps that can waste or invalidate a verification run.

Keep implementation details out of the map. Name only user paths, stable handles, required
state, commands, and observable proof.

## Features

- [Fleet overview](./fleet-overview.md) covers the overview page, its job board, attention
  list, alerts and machine table.
- [Sidebar navigation](./sidebar-navigation.md) covers row selection, the filter, keyboard
  movement, and collapsing machines and runner groups.
- [Machine and runner panes](./machine-and-runner-panes.md) covers a machine's sections, a
  runner's state, and the breadcrumb between them.
- [Queued jobs](./queued-jobs.md) covers the queued-jobs page and the four stuck reasons.
- [Add machine](./add-machine.md) covers the tailnet devices list and the inventory entry for
  each.
