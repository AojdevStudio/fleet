# Tailnet matching

Each inventory host is matched to its tailnet node, even when the app reaches it over LAN SSH
(#37). The first rule that names a node wins: the host's `tailnet` key in the inventory, then
the SSH destination (written or as `ssh -G` resolves it), then the node the machine reported
about itself in its last good SSH read. A matched host's sidebar row is `machine:ts:<node id>`
and its node leaves Add machine. A host reached over LAN keeps its SSH result through a tailnet
outage. A machine without Tailscale reads `Not on tailnet` / `SSH over LAN`, not a red `Not
found`. Two hosts that resolve to one machine both fall back to `inv:<id>` with an identity
conflict, and their changes are blocked.

## Sub-features

- `tailnet-glance` shows the `Tailnet` tile on a machine pane: online with how SSH reaches it,
  offline with last seen, `This Mac`, `Not on tailnet`, or `Not found`.
- `tailnet-details` shows the Tailnet panel under `Details`: status, hostname, MagicDNS,
  addresses and Tailscale SSH.
- `tailnet-id` gives a matched host a `machine:ts:` row and leaves it out of Add machine.
- `tailnet-conflict` shows an identity conflict and blocks changes.

## How to get to it (user POV)

- Choose a machine. The `Tailnet` tile is in the first row of tiles, and the Tailnet panel is in
  `Details`.
- Open `Add machine` to see which tailnet devices no host matches.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The fixture covers matched peers and this Mac only. Every demo host uses MagicDNS.

- **This Mac.** Run `$V browser click '[data-nav="machine:inv:dev-laptop"]'` and
  `$V browser get text main`. The `Tailnet` tile reads `Online` / `This Mac`, and `Details` has
  `Online, this Mac`. There is no `Not found`.
- **A peer.** On `[data-nav="machine:ts:nStudio"]` the tile reads `Online` /
  `Tailscale SSH on`, and `Details` has `studio.demo.ts.net`.
- **Offline peer.** On `[data-nav="machine:ts:nWin"]` the tile reads `Offline` with
  `last seen`.
- **Proof.** `$V capture tailnet-matching dev-laptop` and `$V capture tailnet-matching studio`.

Desktop, live fleet: a host whose `ssh` is a LAN name or IP gets a `machine:ts:<node id>` row
once a good SSH read reported its node, or at once when the inventory has a `tailnet` key. Its `Tailnet` tile reads `Online` with its MagicDNS name, not `SSH
over the tailnet`, and its node is not in Add machine. A host without Tailscale reads `Not on
tailnet` / `SSH over LAN`. This Mac reached by its LAN address reads `Online` / `This Mac`
after its first SSH read, through the node it reports. `GET /v1/machines` on the local API shows
each machine's `tailnetStatus`.

## Gotchas

- `dev-laptop` is `machine:inv:dev-laptop`, not `ts:`. This Mac is never a tailnet peer row.
- Identity conflicts need two inventory hosts for one machine. Report them unproven unless the
  inventory under test already has one.
- Before the first good SSH read, a LAN host with no `tailnet` key stays `machine:inv:<id>`.
