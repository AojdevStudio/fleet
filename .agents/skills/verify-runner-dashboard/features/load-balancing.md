# Load balancing

Load balancing shows the board the app read from the Fleet service's thread broker. It shows
what the board records and nothing more: the requests the broker sent with each verdict, how
many slots each environment holds, and how many each policy host's environments hold against the
limit they share.

## Sub-features

- `lb-row` adds a `Load balancing` row to the Fleet group. Its trailing text is the read state,
  or the held count the broker gave, with `, N waiting` when `totals.waiting` is above 0.
- `lb-status` shows one line under the title: not set up, checking, read at a time, or a failed
  read. A failed read also shows the app's sentence, then the last good board's read time, or a
  line that no read under the saved setting has returned a board, and a `Try again` button that
  asks for a new read through the same refresh as Check now (disabled in the preview).
- `lb-setup` replaces the board when no address is set: `How to set it up`, three steps (the
  address, the token file, the Fleet service form in Settings > General) and `Go to Settings`. No
  sentence says load balancing is on or off, because the app knows only that it has no address.
- `lb-requests` lists the requests newest first, with project and model in full, the recorded
  state, the machine or raw environment ID, and the decision time. The broker's totals sit above
  the list.
- `lb-verdicts` shows each request's verdict per environment, the granted one marked.
- `lb-slots` shows `N of M held` per policy environment, and `N held, not in the policy` for a
  hold on an environment the policy does not name.
- `lb-shared` lists each policy host under `Shared limits`: the holds on all its environments
  against its own limit, as `N of M held by its environment` or `by its K environments`.
- `lb-went-to` puts `Went to` before the machine of a finished request only. A finished key always
  carries the child the caller reported. A held key proves only a grant, so it shows the machine
  icon alone, as do withdrawn and left-to-caller requests.
- `lb-machine` shows one held line on a machine's pane when its host names a T3 environment and
  the board is current or last good. The line is a button that opens the Load balancing pane.
- `lb-settings` saves the Fleet service address and the token file path in Settings. After a
  save the form shows the setting the app stored. A failed save or remove keeps the draft.

## How to get to it (user POV)

- Choose `Load balancing` in the Fleet group of the sidebar.
- Press `ArrowDown` once from the Fleet overview.
- Choose `studio` or `mac-mini-02` in the sidebar to see a machine's line, then choose the line.
- Add `?broker=failed` or `?broker=notConfigured` to the preview URL to see those states.
- Open Settings with the gear in the sidebar footer for the Fleet service setting.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The fixture's board is current, at `https://fleet.demo.example:7480`. It has 6 requests on
  three environments. `studio` names `env-studio`, `mac-mini-02` names `env-mini-02`, and no
  host names `env-dev-box`.

- **Sidebar entry.** Run `$V browser click '[data-nav="load-balancing"]'`. The breadcrumb reads
  `Fleet` › `Load balancing`, the snapshot has `heading "Load balancing"`, and the sidebar row
  reads `Load balancing 2 held, 1 waiting` in the accessibility tree and its tooltip. The row is too
  narrow to show the counts, and the fleet overview's placement card shows them.
- **Status.** `$V browser get text main` has `Read https://fleet.demo.example:7480 at`.
- **Requests.** The same text has `newest 6 of 6`, the line that starts `Broker totals: Waiting 1,
  Held 2, Finished 1, Withdrawn 1, Left to caller 1`, and the six states in this order: `Waiting`,
  `Held`, `Held`, `Finished`, `Left to caller`, `Withdrawn`. Each row has `Decided` and a time.
- **Verdicts.** `$V browser get count '[data-granted]'` prints `4`: the two held, the finished and
  the withdrawn request. The `Left to caller` row has none.
- **Slots.** `[data-section="Slots"]` reads `env-dev-box 0 of 2 held`, `mac-mini-02 1 of 2 held`
  and `studio 1 of 3 held`.
- **Shared limits.** `[data-section="Shared limits"]` reads `dev-box 0 of 2 held by its
  environment`, `mac-mini-02 1 of 2 held by its environment` and `studio 1 of 3 held by its
  environment`. The demo policy gives each host one environment.
- **Went to.** The `Finished` row reads `Went to` before `studio`. No other row has it.
- **Proof.** Run `$V capture load-balancing pane`.
- **Machine line.** Run `$V browser click '[data-nav="machine:ts:nStudio"]'`.
  `$V browser get text '[data-machine-load]'` prints `Load balancing 1 of 3 held`. Run
  `$V capture load-balancing machine`. Run `$V browser click '[data-machine-load]'`: the
  breadcrumb reads `Fleet` › `Load balancing`. On `dev-box` (`machine:ts:nVps`),
  `$V browser get count '[data-machine-load]'` prints `0`.
- **Failed read.** Run `$V browser open "<url>?broker=failed"`, then choose the sidebar row. It
  reads `Read failed`. The pane shows `The Fleet service answered HTTP 503.`, the last board's
  read time, a disabled `Try again`, and the board with `read at` on each section.
- **Not set up.** Run `$V browser open "<url>?broker=notConfigured"`, then choose the sidebar row.
  It reads `Not set up`. The pane shows `How to set it up`, the three steps and a disabled
  `Go to Settings`, and no section.

## Gotchas

- The preview shows the current board unless the URL asks for `?broker=failed` or
  `?broker=notConfigured`. Checking is proven only by `src/components/details/LoadBalancing.test.tsx`,
  and the read itself by `crates/fleet/tests/broker.rs` with fake brokers on loopback.
- `Try again` and `Go to Settings` are disabled in the preview. That a press reaches
  `refresh_now` is not proven there.
- The preview moves the board's clock to page load with every other demo time. Assert states,
  counts and names, not times.
- Settings fields are disabled in the preview. A save runs only in the desktop app, and a
  refused address or path shows the app's sentence as is.
- With demo data the desktop app shows the same fictional board and starts no broker read. A read
  already under way checks for demo data once, just before it sends its request.
