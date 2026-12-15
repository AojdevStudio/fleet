# Add host

Add host lists the tailnet devices that no inventory host names, and shows for each one the
`[[hosts]]` entry to paste into the inventory. Each entry ends with a commented
`# kind = "machine"` line that names the five kinds. Nothing on this page contacts a device. The first
device is open when the page opens. A user opens another device to read its entry and copies it.

## Sub-features

- `add-open` opens the page from the sidebar, with the device count.
- `add-list` lists each offered device by name.
- `add-entry` shows a device's `[[hosts]]` entry and the inventory path to add it to.
- `add-switch` opens another device and closes the first.
- `add-copy` copies a device's entry with `Copy entry`.

## How to get to it (user POV)

- Choose `Add host`, the last row of the sidebar, below a line and outside every group. Its count
  is the number of offered devices. It shows whichever groups are folded.
- Press `ArrowDown` from the row above `Add host`. At the baseline `Central pools` and
  `Not linked to a machine` are closed, so that is the `ci-vm-01` row in `Runners`.

## Driving it with verify.sh

Preconditions:

- Baseline from the map README, with doctor passing.
- The fixture offers 2 devices, `home-nas` and `spare-ubuntu`, with MagicDNS on.

- **Open the page.** Run `$V browser click '[data-nav="add-machine"]'`. The breadcrumb reads
  `Fleet` › `Add host`, the snapshot has `heading "Add host"`, and the sidebar row reads
  `Add host 2`.
- **Keyboard entry.** Choose the row above `Add host`, then press `ArrowDown`. That row is the
  `ci-vm-01` runner VM. Run
  `$V browser click '[data-nav="machine:ts:nCiVm"]'` and `$V browser press ArrowDown`.
  `$V browser get attr '[aria-current="page"][data-nav]' data-nav` prints `add-machine`, and the
  breadcrumb reads `Fleet` › `Add host`.
- **First device open.** The snapshot has `button "home-nas" [expanded=true, ref=…]` and
  `button "spare-ubuntu" [expanded=false, ref=…]`. The text shows `id = "home-nas"` and
  `Add this entry to demo: inventory/fleet.toml.`
- **Open another device.** Run `$V browser find role button click --name spare-ubuntu`. The
  text shows `id = "spare-ubuntu"`, `ssh = "spare-ubuntu.demo.ts.net"` and
  `ssh_transport = "tailscale"`, and `id = "home-nas"` is gone.
- **Copy the entry.** Run `$V browser click '[aria-label="Copy inventory entry"]'` while
  `spare-ubuntu` is open, then `$V browser get text '[role=status]'` within 2 seconds. The
  status reads `Inventory entry copied`.
- **Proof.** Run `$V capture add-machine spare-ubuntu-open` after opening `spare-ubuntu`, and
  `$V capture add-machine copied` right after the copy.

## Gotchas

- The page shows a Tailscale error or a MagicDNS-off note instead of devices when the fixture
  says so. The committed fixture has neither.
- The inventory path in the text is `demo: inventory/fleet.toml`, the demo label, not a real
  file. Never write the entry to `inventory/fleet.toml`.
- `agent-browser clipboard read` fails with `Read permission denied` in this session, so the
  `Inventory entry copied` status is the proof that the copy ran. It does not prove the
  clipboard's contents.
- The status clears after 2 seconds. Read it right after the click.
- A tailnet device that an inventory host already matches (by its `tailnet` key, its SSH
  destination, or the node it reported) is not offered (see [tailnet matching](./tailnet-matching.md)).
  Neither is a device offline and unseen for more than 30 days (#41). The fixture has neither.
