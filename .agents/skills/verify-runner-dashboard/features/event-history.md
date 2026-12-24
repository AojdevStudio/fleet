# Event history

While the app runs, it writes each change it sees on a machine as an event: monitoring started,
went offline, back online, SSH unavailable or recovered, reboot, runner service changed, offline
alert, low or recovered disk space, maintenance start or end, alert after maintenance. Events are
kept on this Mac for 30 days, at most 5,000. The runner overview has a folded fleet-wide `Event history`
whose rows name their machine. Each machine pane has its own, open. Both show 8 rows at first, and
`Show older events` shows more, newest first.

## Sub-features

- `history-fleet` lists the latest events of every machine on the runner overview, each naming its
  machine as a button.
- `history-machine` lists one machine's events on its pane.
- `history-older` shows older events with `Show older events`, and pages through saved history
  in the desktop app.
- `history-empty` reads `No events yet. History starts with the first successful observation.`
  before any event.

## How to get to it (user POV)

- On the runner overview, open the folded `Event history` section.
- Choose a machine. Its pane has `Event history` under `Monitoring`.
- Desktop only: the local API answers `GET /v1/events` on port 47622.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The fixture has 9 events, newest `Low disk space` on `mac-mini-02`.

- **Fleet history.** Run `$V browser click '[data-section="Event history"] button[aria-expanded]'`
  and `$V browser get text '[data-section="Event history"]'`. It shows 8 rows, newest
  `Low disk space` `mac-mini-02` with `/: 5.7% free (14.0 GB of 245.0 GB).`, and
  `Show older events`. `Monitoring started` for `build-linux-01` is not shown yet.
- **Older events.** Run `$V browser find text "Show older events" click`. The ninth row
  (`build-linux-01`) shows and the button is gone.
- **Open a machine from a row.** Choose the machine name on the newest row. Run
  `$V browser click '[data-section="Event history"] button:not([aria-expanded])'`. The breadcrumb
  reads `Fleet` › `mac-mini-02`.
- **Machine history.** On `studio` (`machine:ts:nStudio`), `[data-section="Event history"]`
  lists `Runner service changed` (`studio-1: inactive → running.`), `Reboot observed` and
  `Monitoring started`, with no `Show older events`.
- **Proof.** `$V capture event-history fleet-open` after opening,
  `$V capture event-history fleet-older` after `Show older events`,
  `$V capture event-history row-opens-machine` after the row click and
  `$V capture event-history studio` on `studio`.

Desktop, live fleet: each enabled machine gets `Monitoring started` once the app has a fresh
tailnet reading of it as a peer, or a fresh health read. This Mac needs its health read. A
disabled machine gets none. With more
than 50 events, `Show older events` keeps loading without repeating a row. The cursor can be
checked read-only with `curl -s 'http://127.0.0.1:47622/v1/events?limit=5'`, then `&before=` the
returned `nextCursor`. The next page starts below the first page's last ID.

## Gotchas

- Event times are relative to page load. Assert titles and details, not times.
- The preview never calls the backend. `Show older events` there only shows rows already loaded.
- While you page, the list stops updating. `Show latest events` appears when new events arrive.
- History is local to the Mac running the app. Another Mac's history differs.
