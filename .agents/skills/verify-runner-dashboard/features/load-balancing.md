# Load balancing

Load balancing shows the board the app read from the Fleet service's thread broker. It shows
what the board records and nothing more: the requests the broker sent with each verdict, and
how many slots each environment holds.

## Sub-features

- `lb-row` adds a `Load balancing` row to the Fleet group. Its trailing text is the read state,
  or the held count the broker gave.
- `lb-status` shows one line under the title: not set up, checking, read at a time, or a failed
  read. A failed read also shows the app's sentence, then the last good board's read time, or a
  line that no read under the saved setting has returned a board.
- `lb-requests` lists the requests newest first, with project and model in full, the recorded
  state, the machine or raw environment ID, and the decision time. The broker's totals sit above
  the list.
- `lb-verdicts` shows each request's verdict per environment, the granted one marked.
- `lb-slots` shows `N of M held` per policy environment, and `N held, not in the policy` for a
  hold on an environment the policy does not name.
- `lb-machine` shows one held line on a machine's pane when its host names a T3 environment and
  the board is current or last good.
- `lb-settings` saves the Fleet service address and the token file path in Settings. After a
  save the form shows the setting the app stored. A failed save or remove keeps the draft.

## How to get to it (user POV)

- Choose `Load balancing` in the Fleet group of the sidebar.
- Press `ArrowDown` twice from the Fleet overview.
- Choose `studio` or `mac-mini-02` in the sidebar to see a machine's line.
- Open Settings with the gear in the sidebar footer for the Fleet service setting.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The fixture's board is current, at `https://fleet.demo.example:7480`. It has 6 requests on
  three environments. `studio` names `env-studio`, `mac-mini-02` names `env-mini-02`, and no
  host names `env-dev-box`.

- **Sidebar entry.** Run `$V browser click '[data-nav="load-balancing"]'`. The breadcrumb reads
  `Fleet` › `Load balancing`, the snapshot has `heading "Load balancing"`, and the sidebar row
  reads `Load balancing 2 held`.
- **Status.** `$V browser get text main` has `Read https://fleet.demo.example:7480 at`.
- **Requests.** The same text has `newest 6 of 6`, the line that starts `Broker totals: Waiting 1,
  Held 2, Finished 1, Withdrawn 1, Left to caller 1`, and the six states in this order: `Waiting`,
  `Held`, `Held`, `Finished`, `Left to caller`, `Withdrawn`. Each row has `Decided` and a time.
- **Verdicts.** `$V browser get count '[data-granted]'` prints `4`: the two held, the finished and
  the withdrawn request. The `Left to caller` row has none.
- **Slots.** `[data-section="Slots"]` reads `env-dev-box 0 of 2 held`, `mac-mini-02 1 of 2 held`
  and `studio 1 of 3 held`.
- **Proof.** Run `$V capture load-balancing pane`.
- **Machine line.** Run `$V browser click '[data-nav="machine:ts:nStudio"]'`.
  `$V browser get text '[data-machine-load]'` prints `Load balancing 1 of 3 held`. Run
  `$V capture load-balancing machine`. On `dev-box` (`machine:ts:nVps`),
  `$V browser get count '[data-machine-load]'` prints `0`.

## Gotchas

- The preview shows only the current board. Not set up, checking and a failed read are proven
  by `src/components/details/LoadBalancing.test.tsx`, and the read itself by
  `crates/fleet/tests/broker.rs` with fake brokers on loopback.
- The preview moves the board's clock to page load with every other demo time. Assert states,
  counts and names, not times.
- Settings fields are disabled in the preview. A save runs only in the desktop app, and a
  refused address or path shows the app's sentence as is.
- With demo data the desktop app shows the same fictional board and starts no broker read. A read
  already under way checks for demo data once, just before it sends its request.
