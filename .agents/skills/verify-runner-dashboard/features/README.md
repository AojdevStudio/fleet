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
  `acme-demo`, 10 hosts (6 machines, 1 node, 1 VPS, 1 storage, 1 runner VM), 11 runners, 8 queued
  jobs, 2 tailnet devices offered by Add host.
  When a change edits Rust view code, regenerate the fixture first (see `SKILL.md`).
- The Fleet overview is selected and the sidebar filter is empty. In the sidebar the `Machines`,
  `Nodes`, `VPS`, `Storage` and `Runners` groups are open, every machine is folded (no runner
  rows), and `Rollout`, `Central pools` and
  `Not linked to a machine` are closed. `$V launch` starts there, because each run has its own
  port and so its own empty local storage. To get back, launch a new run.
- Never drive an instance this run did not start, and never the user's preview on port 5487.

## Driving conventions

- Run browser actions through `VRD_RUN=<id> $V browser <agent-browser args>`.
- Prefer the stable handles in `SKILL.md`: `data-nav` row IDs, `aria-label`s, region names and
  headings. Use `find text "<text>" click` only for controls without one.
- Treat every command as literal. Keep quoted selectors and names unchanged.
- Read the result after each action: the breadcrumb, the row with `aria-current="page"`, the
  pane's headings, or the pane text.
- Selection and filter live in the page only, so a reload resets them. Expanded machines, open
  sidebar groups and open overview sections are saved in the browser's local storage for this
  run's origin and stay as they are after a reload.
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
- Live actions (Check now, Run checks, changes, Settings edits, Clear, Send to T3, Fix in T3 Code,
  Prioritize, Maintenance for 1 hour, the local API) are out of reach here. Report them as unproven,
  never as passed.
- Native looks (window glass, title bar, menus) are not in the preview. See them in the
  desktop app with `scripts/desktop.sh` (`SKILL.md`, Desktop proof) before you call a visual
  change done.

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

- [Fleet overview](./fleet-overview.md) covers the home page: health and drift from the last saved
  answer, placement, runner capacity, activity and projects.
- [Runner overview](./runner-overview.md) covers the CI page, its job board, attention
  list, alerts and machine table.
- [Sidebar navigation](./sidebar-navigation.md) covers row selection, the filter, keyboard
  movement, and collapsing machines and runner groups.
- [Machine and runner panes](./machine-and-runner-panes.md) covers a machine's sections, a
  runner's state, and the breadcrumb between them.
- [Queued jobs](./queued-jobs.md) covers the queued-jobs page and the four stuck reasons.
- [Load balancing](./load-balancing.md) covers the thread broker's board: the read status, the
  requests with their verdicts, the held slots, the machine pane's line and the Fleet service
  setting.
- [Add host](./add-machine.md) covers the tailnet devices list and the inventory entry for
  each.
- [Alerts and Needs attention](./alerts-and-attention.md) covers findings, open alerts, their
  action texts and cleared rows.
- [Fix in T3 Code](./fix-in-t3.md) covers the brief a finding sends to T3 Code, and how to read
  it without starting a thread.
- [Event history](./event-history.md) covers the fleet-wide and per-machine history and paging.
- [Source health](./source-health.md) covers the runner overview's line of data sources and their ages.
- [Pool places](./pool-places.md) covers the pool table, place headings, their machines and pool
  runner panes.
- [Machine recording](./machine-recording.md) covers the `Recording` section: Cirro and PR
  evidence.
- [Tailnet matching](./tailnet-matching.md) covers how inventory hosts match tailnet nodes, LAN
  SSH included.
