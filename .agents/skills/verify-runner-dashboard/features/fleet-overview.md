# Fleet overview

The fleet overview is the home page. It shows each machine's health and configuration drift from the
last saved answer of the [read checks](../../../../integrations/read-checks/README.md), then thread
placement, runner capacity, recent activity and approved projects. Opening it starts no check.

## Sub-features

- `home-open` reaches the page from each entry point.
- `home-states` shows one card per machine, with a health state at the top right and a
  configuration state below. Only a clean result from the last 30 minutes has a filled green dot.
- `home-reasons` says why a state isn't clean, on the card.
- `home-missing` shows `Missing` for a machine the answer doesn't cover, and says where to save an
  answer when there is none.
- `home-tiles` shows placement, runner capacity, activity and projects, each with a link to its page.
- `home-refresh` reads the saved answer again. It asks no machine.

## How to get to it (user POV)

- Open the app. The fleet overview is selected at start.
- Choose `Overview` at the top of the sidebar.
- Choose `Fleet` in the top bar from any other page.
- Press `Home` while focus is outside the sidebar filter.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.

- **Entries.** Run `$V browser click '[data-nav="queue"]'`, then each of
  `$V browser click '[data-nav="overview"]'`, `$V browser click '[aria-label="Breadcrumb"] button'`
  and `$V browser press Home`, going back to the queue between them. The row
  `[aria-current="page"][data-nav]` is `overview` each time.
- **States.** Run `$V browser get text '[data-machine="mac-mini-02"]'` and the same for the others.
  Health, then configuration: `studio` Healthy, Match. `mac-mini-02` Fault, Not fully read.
  `dev-laptop` Healthy, Drift. `pve-01` Unknown, Not fully read. `dev-box` Stale, Stale.
  `mac-mini-03` Denied, Denied. `win-builder` Unavailable, Unavailable. `spare-laptop` Healthy, Not
  fully read, with `Not in Fleet's inventory`. `build-linux-01`, `ci-vm-01` and `storage-01` Missing.
- **No answer, and a damaged one.** Open the run's URL with `?checks=missing`, then `?checks=failed`.
  The page names the file, and no card says `Healthy`.
- **Projects.** The card says readiness is unknown. Run
  `$V browser click '[data-tile="projects"] button'`. It then shows `1 of 3 ready` for `acme/api`.
- **Proof.** `$V capture fleet-overview states` at 1180 and at 860 pixels wide, light and dark.

## Gotchas

- The saved answer never refreshes itself. After 30 minutes a live page shows every result except a
  refusal as `Stale`. That is right.
- `As of` on a card is when the check ended, or when a machine that gave no result was asked. `Last seen` is Fleet's own poll. They differ.
- `Home` does nothing while the sidebar filter has focus. Blur it first (`Escape`).
