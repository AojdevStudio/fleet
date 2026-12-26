# Operating a runner fleet

`inventory/fleet.toml` is the local, Git-ignored source of truth for your self-hosted GitHub
Actions runners. It declares the organization, its trusted runner group, every host and runner.
The app compares it with GitHub and with the native service on each machine, shows the result
on each machine's and runner's pane, and makes changes only after you review them. The format,
rules and guards come from Runner Fleet's `bin/fleet` CLI.

The fleet uses long-lived native services: no Docker, Kubernetes, ARC, Ansible or VMs.
GitHub's runner auto-update stays on.

> **Turned off for now:** Apply, Retire and Decommission are disabled until the desired-state
> rewrite. The app shows them disabled with the reason, the engine refuses them, and the local
> API answers any request for them with 403 and the code `action_disabled`. Restart still works.
> The rest of this guide describes how they behave once they come back.

> Checking (status, plan, runner checks, logs) only reads. **Apply** never retires an existing
> runner. **Retire** needs an online, idle, active replacement and the phrase typed, and keeps
> the old directory. **Decommission** needs `decommission = true` in the inventory first, and
> also keeps the directory. Every change opens a review; when you run it, the host is read
> again and nothing happens if it changed since the review.

## Setup

The control Mac needs the tools in the README's [Requirements](../README.md#requirements).
Create your local inventory from the fictional example if it doesn't exist:

```sh
cp -n inventory/fleet.example.toml inventory/fleet.toml
```

Replace the example organization, SSH targets, service accounts and runners with your own
(see [Inventory format](#inventory-format)). Keep private addresses and host-specific operating
notes in `fleet.toml`; only the example is tracked. Override the path with
`RUNNER_DASHBOARD_INVENTORY`. Tests read the example and use fake GitHub and SSH boundaries, so
they don't need your private inventory.

Changes use the GitHub CLI login, never the token stored in Settings. Listing organization
runners needs the `admin:org` scope:

```sh
gh auth refresh --hostname github.com --scopes admin:org
```

For a narrower long-term credential, give `gh` a fine-grained token
(`gh auth login --with-token`) with organization **Self-hosted runners: Read and write**. The
control Mac is the only machine with a durable GitHub credential; the runner machines never get
`gh` or a copy of it. Registration and removal tokens are minted at the moment of use, sent
only over SSH stdin, and never written to the inventory or to generated config.

Before the first apply, create the organization runner group named in your inventory
(**Acme trusted builders** in the example). Give it all private organization repositories and
all workflows in them, with public repositories disabled. That covers every current and future
private organization repository without allowlists. Apply checks this policy and refuses to
register into a looser group; the app never creates or loosens the group.

These are persistent machines: anyone who can change a workflow in an eligible private
repository can run code on them. Keep the runner group restricted to private repositories and
limit write access.

## Inventory format

```toml
[organization]
name = "acme"
url = "https://github.com/acme"
runner_group = "Acme trusted builders"

[[hosts]]
id = "linux"
platform = "linux-x64"
ssh = "builder@linux.example.ts.net"
ssh_transport = "tailscale"
root = "~/gh-runners/acme"
service_mode = "systemd"
labels = ["fleet", "linux-build", "host-linux"]
runners = [{ name = "linux-01", directory = "runner-01" }]
```

An optional top-level `slopalytics_url = "https://…"` key, also written before
`[organization]`, is the Slopalytics address the Recording rows read
(`GET <slopalytics_url>/api/pr-evidence`). It is private like the hosts, so it belongs here and
not in the app. `slopalyticsUrl` in the app's `config.json` overrides it.

An optional top-level `repositories = ["owner/repo", ...]` key, written before
`[organization]`, lists the repositories to watch. When an added GitHub account owns entries
there, the app reads runners from exactly those repositories, and jobs from those and from the
ones a [runner-up coordinator](#central-pools-runner-up) takes jobs from. It never lists the
account's repositories to find them, and there is no cap on how many you list. The dashboard's
runner and job reads skip a listed repository that GitHub reports as archived: its runners take
no jobs, so they don't count as fleet runners. The job scan reads whether a repository is
archived, beside the reads it already makes, and reuses the answer for an hour. One that takes
longer than 3 seconds counts as not archived. The runner read uses the scan's answer and never
waits on it, so an archived repository's runners leave the view after the first job scan. The fleet checks
(**Check now**) still read it, so drop an archived repository from the list. Runners are
read one repository at a time, for an organization too, so the organization runner list is
not called. Without a `runner_group`, the fleet checks read these repositories the same way.

`[organization]` names the organization, its URL (`https://github.com/NAME`) and the runner
group every runner registers into. `runner_group` is optional for monitoring. A personal
account has no runner groups, so without it the checks read runners one repository at a time
through `/repos/{owner}/{repo}/actions/runners` and never call an organization endpoint.
The repositories read are the top-level `repositories` list plus those named in legacy
runners' `replaces` entries. With no runner group and no repository from either, the checks
report that there is nothing to read rather than show an empty fleet. Apply still needs it. Each `[[hosts]]` entry is one machine:

| Key | Meaning |
|---|---|
| `id` | Unique host ID. The local API accepts `inv:<id>` for the host's machine. |
| `platform` | `darwin-arm64`, `windows-arm64`, `windows-x64`, `linux-x64` or `linux-arm64`. |
| `ssh` | SSH target, or `${NAME}` to read it from the environment variable `NAME`. |
| `ssh_transport` | `openssh` (default) or `tailscale`. |
| `kind` | Optional. What the host is, so the app counts and groups each kind apart: `machine` (a physical computer, the default), `node` (a server that hosts VMs, such as Proxmox), `vps` (a server for agentic coding), `storage` (a NAS or other storage box) or `runner` (a VM that exists to run CI). The local API filters hosts with `GET /v1/machines?kind=<kind>`. |
| `root` | The dedicated directory that holds this host's runners. |
| `service_mode` | `launchagent` on macOS, `systemd` on Linux, `windows-service` or `windows-logon` on Windows. |
| `service_account` | Windows only, and required for `windows-logon`. |
| `labels` | Labels on every runner of the host: `fleet`, one platform capability label (`macos-build`, `windows-build`, `linux-build` or `linux-experimental`) and, by convention, `host-<id>`. |
| `enabled` | `false` leaves the host out of checks and changes. Defaults to `true`. |
| `slopalytics` | Optional. The machine's name in Slopalytics, which links its Recording row to its PR evidence: `macmini`, `aojdevmac-m5`, `aojdevlinux`, `aojdevlinux2`, `dev-substrate` or `macbook`. Each name links one host. Without it, the row says the machine is not linked. |
| `tailnet` | Optional. The machine's tailnet node, when SSH reaches it by a name the tailnet doesn't know, such as a LAN address: its node ID, MagicDNS name (`build-box.example.ts.net`), tailnet IP or short name. Without it, the app matches the SSH target, then the node the machine itself reports. |
| `t3_environment` | Optional. The machine's T3 environment ID, as the Fleet broker's `[threads]` policy names it. Each ID names one host. |
| `runners` | The host's runners. Leave it out for a machine watched only for SSH health, such as a central pool's VM or its coordinator. A host without runners needs no labels. |

A runner takes `name`, unique across the inventory, and `directory`, one path component below
`root`. Optional keys: `labels` (added to the host's), `exclude_labels` (host labels this runner
doesn't get; never `fleet`), `replaces = { name, directory }` for the legacy runner it
supersedes (add `repository = "org/repo"` for a repository-level one), and
`decommission = true`. Validation rejects duplicate names or paths, traversal, the wrong service
mode for the platform, and roots outside the runner area.

A Mac runner that runs as a system service (a LaunchDaemon), often under another account, takes
`system_service = "<launchd label>"` and its absolute path as `directory`, which must be
`/Users/<user>/actions-runners/<lane>/actions-runner`. It stays on the host it runs on. Fleet only
watches it: it reads the service's state with `launchctl print system/<label>`, which needs no
access to the other account's files, and compares its labels and status on GitHub. The app offers
no install, start, restart, removal or logs for it, and it can't declare `replaces` or
`decommission`. Its runner version shows as unknown.

```toml
{ name = "mini-cad", directory = "/Users/ci/actions-runners/cad/actions-runner", system_service = "com.example.ci-runner.cad" }
```

## The example fleet

[`inventory/fleet.example.toml`](../inventory/fleet.example.toml) demonstrates macOS LaunchAgents,
Linux systemd, Windows services and Windows logon tasks. It includes a legacy migration, a
decommissioned runner, a GUI lane separated from build work and a Linux canary.

Keep actual hardware, capacity and unattended-setup notes in your private inventory's comments.
A Mac can also use the lane layout, with one runner per lane. Set `root` to
`/Users/<user>/actions-runners` (or `~/actions-runners`) and give each runner
`directory = "<lane>/actions-runner"`. The app accepts no other directory under that root.

Otherwise runners live in one dedicated root per host, for example:

```text
macOS/Linux: ~/gh-runners/acme/runner-01
Windows:     C:\gh-runners\acme\runner-01
```

## Using the app

Machines are the inventory's hosts. The sidebar and the runner overview group them by `kind`:
`Machines`, `Nodes`, `VPS`, `Storage`, and the runner VMs under `Runners` beside the central
pools and unlinked runners. Each host is matched to its tailnet machine (as `ssh -G`
resolves its target) and listed with its runners: declared runners, legacy runners
still present, runners pending decommission, and GitHub runners whose labels name it. `host-<id>`
names a host in every account the app watches, even a host with no `labels`, such as a VM watched
for SSH health whose runner was registered by hand. A `host-*` alias a host lists names it too.
Labels compare without case, and a label two hosts claim (IDs that differ only in case, an alias
both list, or another host's `host-<id>` that a host lists) names neither. A runner whose labels name two hosts stays unlinked. The runner a
host's declared name finds stays on that host, and a runner-up pool runner never moves by label,
even before the coordinator's first read.
A tailnet device outside the inventory is never a machine, and is never contacted or alerted on.
A machine joins the fleet when you add a `[[hosts]]` entry for it, in the format described above.
The inventory needs at least one host, so add the first one by hand.

**Add host** in the sidebar lists the other macOS, Linux and Windows devices on your tailnet
by name and shows the `[[hosts]]` entry to paste for each. It reads only the tailnet snapshot the
app already holds and never contacts a listed device. Tailscale doesn't report a machine's CPU,
so check `platform` before you save: a Windows entry may need `windows-arm64`, and an Intel Mac
can't be added, since only `darwin-arm64` is supported. Add host needs MagicDNS. An entry
uses the device's MagicDNS name, and Tailscale SSH when the device offers it. A device without a
MagicDNS name gets no entry. With MagicDNS off,
the pane offers no entry and says to turn MagicDNS on or add the machine by hand, because no
target works for both OpenSSH and `tailscale ssh` without it. If the latest Tailscale read failed,
the pane lists no devices and says why. A device that is offline and that Tailscale last saw more
than 30 days ago is not offered: that is longer than the app keeps event history. A spare that
stays off longer can still be added by hand.

Add host leaves out this Mac, the device each machine row shows, and a device whose MagicDNS
name or tailnet IP is already a host's SSH target. For a host whose machine row shows no device,
it also leaves out any device whose MagicDNS name, short name or tailnet IP equals the host's
`id`, its `ssh` target, its resolved SSH hostname, or the first DNS label of either SSH name.
Disabled hosts count. It hides a device on any sign of a match, so a hidden device can still be
added by hand. It can still offer a device that the inventory holds under an unrelated name, for
example behind an alias that resolves to a LAN address. So check that a device isn't already in
the inventory under another name before you paste its entry.

- **Check now** (runner overview) or **Check** (a machine) reads GitHub with `gh` and probes hosts over
  SSH (`tailscale ssh` for `ssh_transport = "tailscale"`). The app checks once at launch, then
  on demand; health and local runner facts are also read over SSH every minute. An unreachable
  GitHub or host shows as *unknown*, never as missing, and one failure doesn't hide the other
  hosts.
- **Run checks** runs the runner checks (`doctor` in the CLI and the local API): SSH identity,
  prerequisites, disk, power policy and, for logon-task hosts, auto-logon and the active
  session. Results show on each machine.
- **Review apply…** (a machine's Changes section) installs or reconciles that host's runners:
  missing runners, labels, trusted-group membership, stopped services. On a host whose runners
  replace legacy ones, it applies one runner at a time.
- On a runner's pane: **Restart…** (only when it's idle), **Retire…**, **Decommission…**, and
  **Diagnostic log ▸ Show last 200 lines**, a read-only tail of its newest `_diag/Runner_*.log`.
- The Windows service-account password (`service_mode = "windows-service"` with
  `service_account`) and a Linux sudo password (for hosts without non-interactive sudo) are
  typed into the review when needed, used once, and never stored.

A new runner is installed like this:

1. Refuse GitHub-name collisions and non-empty, unexpected directories.
2. Fetch the current Actions runner release metadata from GitHub.
3. Download on the machine and verify the SHA-256 digest GitHub publishes.
4. Mint and send a short-lived registration token.
5. Register directly into the trusted group (`--runnergroup`), configure the directory and
   native service, and hold the service stopped.
6. Check and fix custom labels and group membership through the API.
7. Start the service only then, so an interrupted apply leaves a runner that can't take work.

Labels on an existing runner are changed through the labels API. A runner is never
re-registered and `--replace` is never used.

For a read-only JSON report without the app:
`cargo run -q -p fleet --example fleet -- status --json` (also `inventory`, `plan`, `doctor`,
and `health HOST`).

## Parity with Runner Fleet

`scripts/fleet-parity.sh` runs the read-only commands (`inventory`, `status`, `plan`, `doctor`)
through Runner Fleet's `bin/fleet` and through this port, and compares the JSON. It needs a
Runner Fleet checkout (`RUNNER_FLEET_DIR`, default `~/Code/soloterm/runner-fleet`) and python3.
It reads `RUNNER_DASHBOARD_INVENTORY` like the app. Free-disk numbers and runners outside the
inventory are ignored, since they move between the two runs.

```sh
scripts/fleet-parity.sh              # all four commands
scripts/fleet-parity.sh plan doctor  # selected commands
```

## Prepare projects for placed T3 work

T3 can place a research or review task on another machine only when that machine has the
repository, a T3 project for it, the right commit and a ready model, and when the Fleet service
allows it. `projects` checks all of that and prepares the parts that are missing.

Copy `inventory/projects.example.toml` to `inventory/projects.toml`, which Git ignores, and list the
machines, the approved repositories and the folder for each one. Only a listed repository on a
listed machine is ever cloned or added.

```sh
cargo run -q -p fleet --example projects -- plan
cargo run -q -p fleet --example projects -- apply --machine linux --repository github.com/acme/app
```

`plan` reads every machine at the same time and changes nothing. For each project and machine it
says ready, the steps that are missing, or each reason in plain words. `apply` needs a machine or a
repository. It reads again, runs the steps, and reads once more. A repeat does nothing. It fails when
a step fails or when something needs a person first.

Ready means the machine is prepared and the Fleet service would consider it: the project and the
machine are allowed, and a place and a provider are free. It is not a promise. The service reads each
machine's load when T3 asks it to place a task, and it can pick another machine then. Model
readiness is what T3 last saw, so an expired sign-in shows only after T3 checks that provider again.

| Step | What it does |
| --- | --- |
| `clone` | Clones into a path that holds nothing. The clone is built in a new private folder beside it, checked for the commit, and then moved into place. |
| `fetchCommit` | Fetches the default branch's commit, or the one in `--commit`. It adds objects and moves no branch. |
| `addToT3` | Runs `t3 project add` on that machine. |

Setup never changes a file, branch or remote in an existing checkout, and changed files don't stop a
machine from taking work, because each placed child gets its own worktree. It leaves these alone
and says why: a folder that holds something else, a checkout of another repository, a project that
T3 already has in another folder, a repository that T3 has more than one project for, and a project
someone archived in T3. If a setup is killed while it clones, a hidden `.<name>.fleet-*` folder can stay
beside the path. It is safe to delete.

One gap stays open. `t3 project add` has no way to refuse an archived project. Setup reads T3's list
just before it runs that command, so only a project archived in that short time comes back. Archive
it again if that happens.

To undo a step, run `t3 project remove` for a project it added, and delete a folder it cloned. A
fetched commit needs no undo.

It does not change the Fleet service's own list. When a row says the service does not allow a
project or does not list the machine, an operator edits `[threads]` there
([T3-THREADS.md](T3-THREADS.md)). It installs nothing, so a machine whose T3 does not take placed work
needs the build from [the T3 integration](../integrations/t3/README.md). Nothing here picks a machine:
the Fleet service still does that for each task.

## Workflow routing

Normal jobs route by the trusted group and a capability label, never a host:

```yaml
jobs:
  macos-build:
    runs-on:
      group: Acme trusted builders
      labels: macos-build
```

Use `windows-build` or `linux-build` for the other platforms, and add `xcode` when the job needs
Xcode. `host-*` labels are for diagnostics, not workload placement.

GUI E2E jobs select `macos-e2e`, `windows-e2e` or `windows-e2e-x64`. These are runner labels in
the inventory, never host labels. One eligible runner per lane serializes GUI jobs on that
desktop while builds use the other runners. The GUI slots use
`exclude_labels = ["macos-build"]` so builds can't occupy the desktop. Keep every label in the
inventory: apply removes custom labels the inventory doesn't declare.

Labels only govern GitHub scheduling. Manual GUI runs over SSH must use the desktop repository's
E2E harness and its singleton lock. A healthy runner service doesn't prove an interactive
desktop is ready.

## Native services by platform

| Platform | Service | Operating condition |
|---|---|---|
| macOS | per-user LaunchAgent | Jobs use the service owner's logged-in session (Xcode, keychain, GUI). Runners start after that user logs in following a reboot. |
| Linux | systemd | Starts before login and survives reboot. Install needs non-interactive sudo (or the sudo password in the review) for dependencies and the service, unless SSH logs in as root, which needs no sudo. |
| Windows | service (`windows-service`) | Starts without login. Harden AC sleep and reboot policy, and make sure the service identity can reach every tool and certificate it needs. |
| Windows | logon task (`windows-logon`) | Runs `run.cmd` in `service_account`'s interactive desktop session, so GUI/WebView tests see a real desktop instead of Session 0. Needs auto-logon for that account; runner checks verify it. |

**Windows service identity.** The default runner service identity is `NETWORK SERVICE`, which
has no developer profile, certificates or per-user tool state. When jobs need a real build
user, set `service_account` (for example, `.\builder`) to keep its tool and profile state. The
password is asked for in the review. Runner checks can't prove a signing certificate is usable;
check that with a trusted test workflow.

**Interactive Windows runners** (`service_mode = "windows-logon"` with `service_account`).
Apply configures the runner without `--runasservice` and gives the account Modify on the runner
directory. It registers a Scheduled Task, `runner-fleet-NAME`, that starts `run.cmd` at that
account's logon with an interactive, non-elevated principal, under a headless console so no
window can be closed by accident. Task Scheduler only retries launch failures, so a second
trigger repeats every 5 minutes; it's skipped while the runner runs and only fires while the
account is logged on. The task stays disabled until group membership and labels are verified.
A `.fleet-task` marker in the runner directory lets status, restart, retire and decommission
find it; the runner counts as running when its own `Runner.Listener` is alive. No password is
sent. Set up auto-logon with Sysinternals Autologon before applying (it stores the credential
as an LSA secret). Keep that desktop dedicated to CI: signing another user in at the console
disconnects the runner's session, leaving it online without a live display.

**Modern Standby.** On an S0 laptop, turning the display off can enter standby even with sleep
set to never. Check AC sleep, display-off, lid actions and networking connectivity in standby
if the runner, Tailscale or SSH disconnects. A local policy at
`HKLM\SOFTWARE\Policies\Microsoft\Power\PowerSettings\f15576e8-98b7-4186-b944-eafa664402d9`
overrides the plan; its `ACSettingIndex` must be `1`, and a change takes effect after reboot.
Runner checks report each `power:*` setting. Nothing here ever changes power settings.

Runners that share a user account also share its caches and machine access; concurrent jobs
are not isolated. Record each host's capacity and operating constraints in the private inventory.

**Tailscale SSH hosts** use `ssh_transport = "tailscale"` and explicit
`builder@HOST.example.ts.net` targets; scripts and transient passwords go over stdin. Tailscale
SSH must already be enabled and authorized on the machine. On macOS that means the open-source
`tailscaled`; the App Store and standalone apps don't serve Tailscale SSH.

**Linux host mutation lock.** Mutating worker operations (`apply`, `retire`, `decommission`,
`start`, `restart`) acquire a host-wide lock at `/run/lock/runner-fleet-mutation.lock`. On
distributions where `/run/lock` is root-owned (`0755`), provision the lock at boot with
`systemd-tmpfiles` (once created, narrowly scoped non-interactive `sudo` only needs `true` for
the `sudo -n true` probe plus the service commands):

```sh
printf 'f /run/lock/runner-fleet-mutation.lock 0644 root root -\n' | sudo tee /etc/tmpfiles.d/runner-fleet.conf
sudo systemd-tmpfiles --create /etc/tmpfiles.d/runner-fleet.conf
```

**NixOS.** Before the first apply, copy
[`crates/fleet/scripts/nixos-runner-prerequisites.nix`](../crates/fleet/scripts/nixos-runner-prerequisites.nix)
to `/etc/nixos/runner-fleet-prerequisites.nix`, import it, and run
`sudo nixos-rebuild switch`. It supplies `nix-ld` libraries, `/bin/bash` for the runner and its
auto-update scripts, and the `/run/lock/runner-fleet-mutation.lock` tmpfiles rule. Apply then generates a per-runner module,
`/etc/nixos/runner-fleet-NAME.nix`, imports it while keeping a backup of
`configuration.nix`, and rebuilds; the service stays closed until labels and group membership
are verified. Don't also enable `services.github-runners` for inventory runners.

## Add a host

1. Make sure it's on the tailnet and reachable over SSH from this Mac: Remote Login on macOS,
   OpenSSH Server on Windows, or Tailscale SSH. Its host key should already be trusted; the app
   never adds host keys.
2. Add it to `inventory/fleet.toml` (see [Inventory format](#inventory-format)):

   ```toml
   [[hosts]]
   id = "ubuntu-mini-01"
   platform = "linux-x64"
   ssh = "builder@ubuntu-mini-01.example.ts.net"
   ssh_transport = "tailscale"
   root = "~/gh-runners/acme"
   service_mode = "systemd"
   labels = ["fleet", "linux-build", "host-ubuntu-mini-01"]
   runners = [{ name = "ubuntu-mini-01-01", directory = "runner-01" }]
   ```

3. In the app: **Check now**, then **Run checks** for the new host, then **Review apply…**.

### The Mac the app runs on

The app can list the Mac it runs on as a fleet machine without SSH to itself, so Remote Login
can stay off. A host is this Mac only when all of these hold:

- Its `ssh` value is written as exactly `localhost`, `127.0.0.1` or `::1`, with no `user@`
  part. A `${NAME}` value never counts, whatever it expands to.
- Its `ssh_transport` is `openssh` (the default), and it isn't a Windows host.
- `ssh -G` for that target still names `localhost` or a loopback address as its `hostname`,
  and its `user` is the account the app's process runs as (what `id -un` prints, not `$USER`).
  A `HostName` or `User` line in `~/.ssh/config` can change either.

Any other host is checked over SSH, even one named like this Mac on the tailnet. Two inventory
hosts that are both this Mac are an identity conflict.

The app only reads this Mac. It runs the same health probe, runner probe, checks, runner logs
and runner-up reads as local processes (`/bin/bash -s`), and Tailscale's own status never hides
it. It refuses every runner change there (apply, restart, retire, decommission) with "The app
doesn't change runners on the Mac it runs on. Use Runner Fleet on this Mac." When the app can't
read its own account, it refuses changes on any host written as a loopback target too. Its
runners link by their `host-<id>` label as on any host.

```toml
[[hosts]]
id = "macbook"
platform = "darwin-arm64"
ssh = "localhost"
root = "~/gh-runners/acme"
service_mode = "launchagent"
labels = ["fleet", "macos-build", "host-macbook"]
runners = []
```

## Replace and retire a runner

Never move or rename a configured runner directory: LaunchAgent plists hold absolute paths.
Declare the new runner with `replaces = { name = "...", directory = "..." }`, install it beside
the old one, check it, and only then retire the old one. Capacity never drops.

1. **Review apply…** for the new runner only. The old one is untouched.
2. **Check now**: both online, both services active. Let it take a real CI job before
   retiring anything.
3. The legacy runner's pane now offers **Retire…** (the plan says *retire-legacy*, not
   *preserve-legacy*). Type the phrase it asks for. The old directory is kept for recovery.

Stop if GitHub or the host can't be read, the new service is inactive, the replacement is
offline or busy, or the old runner is busy. Runner workspaces are disposable: `_work` isn't
copied.

## Decommission a runner

Remove capacity without a replacement by declaring it first, so no later apply reinstalls it:

```toml
runners = [{ name = "linux-01", directory = "runner-01", decommission = true }]
```

The runner then shows *decommission pending*, and its pane offers **Decommission…**. It refuses
a busy runner. It also refuses, for manual inspection, a GitHub entry whose directory isn't
configured and a configured directory with no GitHub entry. Otherwise it stops and uninstalls
that exact service and deregisters with a short-lived removal token; on NixOS it also removes
the generated module, keeping a `configuration.nix.before-decommission-NAME` backup. An offline
registration with no directory is deleted through the API. It always waits until GitHub stops
listing the name and keeps the runner directory. The entry stays in the inventory as a
tombstone that reserves the name and path; remove it, and the directory, later and
deliberately.

## Recovery

- **Install failed before registration:** fix the reported prerequisite. A partial, unconfigured
  extraction in the new directory needs manual inspection; nothing overwrites unexpected data.
- **Registered, but the group or labels failed:** don't retry blindly. The plan shows the
  drift, and **Review apply…** fixes it through the API.
- **Service down, runner idle:** **Restart…**, then **Check now** and **Diagnostic log ▸ Show
  last 200 lines**.
- **Retire or decommission interrupted:** **Check now** and inspect both registrations. If the
  service is gone but GitHub still lists the runner, decommission again. Never re-register a
  decommissioned name without first removing its tombstone.
- **Restoring a retired runner:** its files are still at the legacy path, but its registration
  is gone. That's a manual procedure, not an automatic rollback.

There's no recursive cleanup. Remove old directories by explicit path, separately.

## Troubleshooting

| Symptom | Check |
|---|---|
| GitHub columns are *unknown* | `gh auth status --hostname github.com`; refresh `admin:org`, or re-run `gh auth login` with a suitable token. |
| "runner group 'NAME' does not exist; create and restrict it in GitHub first" | Create the group named in the inventory and restrict it. The name is case-sensitive. |
| Host can't be read | Check whether it is awake and reachable over Tailscale and SSH. |
| macOS runners offline after a reboot | Log in as the LaunchAgent owner. |
| Linux install fails on sudo | Use the sudo password field in the review, or configure narrowly scoped non-interactive sudo (allowing `true` for the `sudo -n true` probe plus the service commands, and `/etc/tmpfiles.d/runner-fleet.conf` when `/run/lock` is root-owned). |
| Windows job can't see a certificate or profile | Check the runner's service identity; use a dedicated build account only when needed. |
| Logon-task runner offline | **Run checks**: auto-logon must be set and the account's session active. |
| GUI E2E fails with focus or visibility errors on a Mac | A locked desktop fails every GUI test: check `IOConsoleUsers`' `CGSSessionScreenIsLocked`. |
| "GitHub name exists but exact local directory is missing" | Resolve the collision by hand. Apply never uses `--replace`. |
| Local `.runner` exists but GitHub has no runner | Inspect before re-registering. Apply won't tear it down. |

## Central pools (runner-up)

The app can show [runner-up](https://github.com/kunchenguid/runner-up) central pools beside
the long-lived runners. Name the coordinator in the inventory:

```toml
[runner_up]
host = "coordinator"                         # the inventory host that runs runner-up
config = "~/.config/runner-up/config.json"   # its config file on that host
pools = ["central-linux", "central-linux-kvm", "central-macos"]  # optional; all pools when left out
# program = "runner-up"                      # optional
# tart_host = "mac"                          # optional; the Mac whose tart VMs are listed
```

Write `[runner_up]` before the first `[[hosts]]` entry. The coordinator host can have no
runners. Every minute the app runs `runner-up status --config <config>` and reads the config
file over the host's SSH path. On a Mac it also runs `tart list`. The runner overview shows each
pool's places and how many are free, busy or unavailable, the waiting jobs and the running
tart VMs. `GET /v1/pools` on the local API returns the same data. Nothing here changes the
coordinator.

When GitHub holds a pool's jobs that the coordinator never listed, **Needs attention** shows one item
for that pool with its free places
([how it is decided](ARCHITECTURE.md#jobs-the-coordinator-never-heard-of)).

runner-up registers each one-job runner on GitHub as `runner-up-<place id>-<number>`. The app
shows such a runner under its place in the pools section, not under **Not linked to a
machine**. The place id is the text between `runner-up-` and the last dash, and it must be a
place the pools section shows, so `ci-linux-1` never claims `runner-up-ci-linux-10-…`. With a
`pools` list, places that serve only other pools are not shown, and their runners stay
unlinked. Before the coordinator's first read there are no places, and these runners stay
unlinked.

Each place links to the fleet machine it runs on, from the coordinator's latest read. runner-up
runs a machine without an `ssh` value, or with a loopback one such as `localhost`, on the
coordinator, and reaches one whose `ssh` value is a single destination there. A place links when exactly one inventory host is that machine: the
coordinator host, or a host whose `ssh` target, or the hostname `ssh -G` resolves it to, is that
destination. A jump through `-J localhost` also links to the remote destination. Other SSH options
leave the place unlinked because they can change where SSH goes. The place's machine name in the pools section and on a pool runner's pane
then opens that machine. While the coordinator can't be read, no place is linked, and a pool
runner's pane names no machine. A pool
runner still counts in the runner totals and shows under **Running now** while it works.
`GET /v1/runners` gives each one a `place`.

## Rollout to the central pools

The **Moving to central** and **Retiring** views follow each repository's move to the central
pools. For now their data is a list you keep in the inventory:

```toml
[[rollout]]
repo = "acme/web"
state = "green"               # registered, pr-open, green or merged
old_runners = ["linux-01"]    # long-lived runners the repository used before
safe_to_retire = false        # set to true once nothing needs the old runners
```

**Moving to central** counts the repositories in each state and lists them. **Retiring**
lists each repository's old runners with what GitHub reports for them, and whether they are
safe to retire. An old runner is linked only when exactly one runner of the repository's owner
has that name. A runner of another account, or a name two runners share, stays unlinked. `GET /v1/rollout` on the local API returns the same data. Both views only read.
