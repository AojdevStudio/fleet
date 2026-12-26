# Runner Dashboard architecture

A macOS app with a local Rust core, a React UI, and read-only monitoring over Tailscale and SSH.
Nothing is installed on the machines. A bounded local journal keeps observed events.

## Code layout

| Path | Responsibility |
| --- | --- |
| `crates/fleet` | GitHub and Tailscale reads, SSH collection, desired state, view derivation, demo data |
| `src-tauri` | Desktop commands, menus, windows, polling and GitHub Keychain storage |
| `src` | React screens and generated Rust view bindings |
| `inventory/` | The private `fleet.toml` and the tracked example; see [FLEET.md](FLEET.md) |

## Data flow

Tailscale is read every 15 seconds, GitHub runners every 20 seconds, GitHub jobs every 45 seconds,
and machines over SSH, the runner-up pools and Slopalytics every 60 seconds after the previous round
completes. Each source has its own loop, so a slow or failing one never holds up another. Refresh
Now wakes the pollers. SSH rounds coalesce and use at most four concurrent sessions. Blocking remote
commands run off the async runtime, with a 30-second timeout per machine.

Each read also has a deadline (`engine::deadline`): Tailscale 20 seconds, each machine 45, the
pools 75, Slopalytics 15, and each GitHub account's runner list 60 and job scan 90. A read past
its deadline records that as its error and keeps its last good read and its time. The Overview
shows each source's last good read on one line, with a failing source in red.

`machine.rs` combines the native health script with the inventory runner probe in one SSH
session. macOS uses sysctl, vm_stat, top and df; Linux uses procfs and df; Windows uses CIM.
An unavailable metric remains null. Truncated responses, invalid numbers and incomplete runner
lists fail the read. The runner probe checks only declared and legacy paths and native service
state. No runner credential files are read.

The same SSH session includes native machine diagnostics. `machine_diagnostics.rs` interprets
selected facts from Tailscale, pmset, systemd/logind or Windows powercfg, alongside disk and runner
facts. Only selected Tailscale preference fields are returned; raw preferences and private state
never leave the machine. Checks distinguish pass, warning, information and unknown. An incomplete
diagnostic section becomes unknown without discarding otherwise valid health and runner data.
Diagnostics inherit the health observation's timestamp and freshness. Fleet warnings use only
fresh, connected observations.

The inventory chooses `ssh` or `tailscale ssh`. OpenSSH uses batch mode, trusted host keys, no
agent forwarding and no port forwarding. Scripts travel on stdin, never as long command-line
arguments; Windows scripts are a base64 line read with `[Console]::In.ReadLine()`, so nothing
waits on stdin EOF through cmd.exe. Only inventory hosts are inspected: `MachineSource::inspect`
takes an inventory `Host`, so there is no way to point an SSH check at a tailnet device outside
the inventory.

Each result is a timestamped observation. Errors are recorded beside the last successful read.
`derive(config, observations, plan, now, source)` produces the complete view without I/O.
Machines use `ts:<node id>` as their UI identity, or `inv:<host id>` without a tailnet match.
Inventory SSH aliases resolve through `ssh -G`. Machines are the inventory's hosts only. A tailnet
device no host claims gets no machine view, no SSH read, no issue and no monitoring state. A
machine joins the fleet only when the inventory gets a `[[hosts]]` entry for it
([FLEET.md](FLEET.md)). Without a loaded inventory there are no machines.
Add host (`add_machine.rs`) lists desktop and server devices by name from the tailnet
snapshot, in `FleetView.tailnetDevices`, each with a `[[hosts]]` entry whose ID no inventory host
or other entry uses. `tailnet_devices` holds the whole matching rule in one function. Tailscale
reports this Mac apart from its peers, and machine assembly also drops the self node by ID, so
this Mac is never offered. Add host offers entries only when Tailscale reports MagicDNS on. An entry uses the device's
MagicDNS name, and Tailscale SSH when the device offers it. With MagicDNS off, the pane offers no
entry and says why. A device with no usable
target gets no entry. The device a host's machine row shows is left out. A device
whose exact MagicDNS name or tailnet IP is already a host's SSH target is never offered, so a
pasted entry can't repeat one. For a host whose row shows no device (no match, this Mac, or an
identity conflict), any device the host plausibly names (by `id`, written SSH target or `ssh -G`
hostname, also by first DNS label) is left out. Disabled hosts count. The rule hides on any sign
of a match. A device the inventory holds under an unrelated name, such as behind an alias that
resolves to a LAN name, is still offered, so the pane asks the user to check before pasting.
Nothing is offered without a loaded inventory, or while the latest Tailscale poll failed. A device
that is offline and was last seen longer ago than the event history window (30 days) is not
offered. Machine
rows keep the last good peer data then.
Monitoring keys history by inventory host. History that older versions saved under a tailnet key
(`ts:<node id>`) belonged to devices outside the inventory, so it is dropped from memory when the
history loads and from the file at the next history save.
When the inventory fails to load, the overview says why, with the error and the inventory path.

The UI receives fleet-updated events after polls and every five seconds so ages advance.

## Event history and alerts

`monitoring/` evaluates transitions every five seconds and writes `monitoring.json` beside the
app settings, off the async runtime. It keeps at most 30 days and 5,000 events, and checkpoints
baselines at least once a minute. History is collected only while the app runs; it can't
reconstruct events between checks. Transitions are saved atomically before a notification can
be requested; failed writes keep notifications pending, and corrupt or newer-format files are
preserved with a visible storage error. History pages use an exclusive, monotonic event-ID
cursor.

Offline alerts require three continuous minutes of fresh tailnet observations, with a healthy
local Tailscale connection; a local Tailscale outage, stale data or a gap in observations
doesn't accrue time. Low-disk alerts require distinct SSH samples below 10% free at least 60
seconds apart, and clear at 12%. Active disk conditions are grouped into one alert per machine;
equal capacity readings share one detail line. Unknown or stale observations can't clear an
alert. SSH counts as unavailable once its last working read is three minutes old, across
observations with no gap over a minute, the way an offline alert waits. A short blip writes no
unavailable and recovered pair, and a recovery always follows a reported outage. SSH events are
history only and never notify. OS boot-session IDs detect observed reboots; uptime jitter doesn't.
Service events
describe observed state transitions and can't count restarts between samples.

Desktop notifications are opt-in and batched per monitoring round by the Tauri shell. Each new
alert and recovery is announced once, after its history is saved. A one-hour maintenance pause
suppresses delivery for that machine while keeping events and in-app alerts; an unresolved
alert first raised during the pause is announced once when it ends. Persisted baselines and
announcement state prevent duplicates after a restart. Stable inventory keys preserve history
across tailnet node replacements; a changed SSH target resets alert and boot baselines. Demo
history is fictional, generated separately, and never touches the journal or sends alerts.

## Status rules

- Installed/configured and service state come from SSH; connected, busy and idle come from GitHub.
  A running service doesn't prove that a runner is idle.
- Machine facts become stale after 150 seconds or a failed check. Old values remain visible with
  their original timestamp. A changed SSH target never inherits the previous target's health.
- GitHub runners become stale after 150 seconds; jobs after 300 seconds. Without fresh GitHub
  runner data, activity is unknown. Current jobs require an actual runner_id match in the jobs API.
- Elapsed time never labels a running job stuck. Machines and runners sort by name, independent
  of status.
- A runner matches a queued job when it has every label the job asks for and, for a repository
  runner, belongs to the job's repository. That isn't a promise of scheduling, because group
  access can also affect eligibility.
- A queued job is stuck when no runner matches it, when every match is offline or has no recent
  status, or when it had waited over 30 minutes when the last job scan began while a match was
  already idle and that scan didn't see it working. A job waiting while every match is working is not stuck. Until the first runner
  list arrives, a job waits with matching unknown instead of being stuck. Stuck jobs show on the
  overview's job board and the Queued jobs page, not under Needs attention.
- A runner-up pool's job is stuck only when the coordinator doesn't list it, as described below.
- Fresh SSH runner facts update displayed inventory drift. Every change still re-reads the host
  through the desired-state engine before review and again before execution.

### Jobs the coordinator never heard of

Jobs wait in a full pool and in a broken one. The coordinator's list tells them apart: in a full
pool it lists every waiting job. `unlisted.rs` compares GitHub's queue with that list and raises one
issue for a pool, with its free places, when all of this holds for a job:

- Two coordinator reads in a row don't list it as waiting, starting or running. Failed reads
  don't count either way.
- GitHub had already held it for 10 minutes at each of those reads.
- A job scan that began after both reads still finds it queued. Without that, a job that ran and
  finished between a scan and a read would look the same.

So an issue appears 10 to 14 minutes after the job was queued. It goes away when a read lists the
job or a scan no longer finds it queued. When the latest read or scan failed, the issue stays and is
marked stale. It shows in the app and the local API, and never as an alert or a notification.

Two cases are not covered. The coordinator prints a job's repository, pool and name but no ID, so
an old entry with the same three can hide a job. A job the coordinator lists but never places
raises nothing.

The job scan also reads the repositories in the coordinator's config that the inventory's list or
the recent repositories leave out, so a pool job is compared wherever it waits. Their runners are
not listed. Repositories picked in Settings, or none, are read exactly as set.

## GitHub and local access

Monitoring uses the GitHub CLI login by default, held in memory, or a pasted token kept in the
macOS Keychain. Changes always use the `gh` login ([FLEET.md](FLEET.md#setup)). Org runner lists
and per-repository workflow jobs are fetched separately; repository scope is configurable in
Settings.

The local HTTP API ([HTTP_API.md](HTTP_API.md)) captures one fleet snapshot per request off
the async runtime and adds provenance and a content-based revision to the response. The shared
`issues` derivation feeds both the desktop's attention rows and `/v1/issues`; active alerts
replace duplicate disk and offline rows. Each issue carries an action text and a fingerprint,
both set in `issues.rs`. Clear saves an issue's ID and fingerprint in `cleared-issues.json`
beside the app settings. The issue stays hidden while the fingerprint holds, and comes back
when it changes or when the issue returns after its source showed it gone: a loaded
inventory for the inventory error, that plus readable history for an alert, a fresh SSH read for a machine finding, a Tailscale read for a Tailscale finding. Clear and bring
back are Tauri commands; demo data keeps clears in memory. The OpenAPI 3.1 contract derives view schemas from the
Rust types. `POST /v1/checks` runs the same read-only refresh, inventory check and runner checks
as the app, waiting for automatic checks already in flight; the regular poller still coalesces
redundant refreshes.

Demo data passes through the same derivation. Demo mode disables live polling and runner changes.
Tests replace GitHub, SSH and service boundaries; they never contact real hosts or the org.

## Desired state (Runner Fleet, merged)

`crates/fleet/src/desired/` ports Runner Fleet's Python (`model`, `inventory`, `github`,
`remote`, `state`, `plan`, `operations`), with its tests in `desired/tests.rs`. It keeps the
file format, rules and messages, including `exclude_labels` and the `windows-logon` service mode
(`desired/windows_logon.rs`), where the runner runs in an auto-logged-on desktop session for GUI
tests. It differs only in the hardening listed below. The machine scripts
(`crates/fleet/scripts/`) are embedded with `include_str!`, and their RF_* values travel in the
script on SSH stdin.

- **Boundaries:** `CommandRunner` runs `gh`, `ssh` and `tailscale`. `FleetGithub` and
  `FleetRemote` are traits, so tests fake GitHub and hosts and never contact either.
- **Pure core:** `state::build_status_rows` and `plan::generate_plan` are pure functions of
  (inventory, snapshot). An unreachable GitHub or host becomes "unknown"/`inspect`, never
  "missing".
- **Guards kept from Runner Fleet:**
  - No `--replace`; configured runner directories are never moved or deleted.
  - A name collision or orphan refuses apply.
  - A busy runner is never restarted or removed.
  - Retire needs an online, idle, labelled, in-group, active replacement.
  - Decommission needs `decommission = true`.
  - A migrating host applies one runner at a time.
  - The runner group policy is validated before registering.
- **Hardening:** OpenSSH runs with `StrictHostKeyChecking=yes`, `ForwardAgent=no` and
  `ClearAllForwardings=yes`. Passwords come from the review form, not environment variables,
  held in a `Transient` whose `Debug` hides the value.
- **Engine (`engine_desired.rs`):**
  - `desired_refresh`/`desired_doctor`/`desired_logs` are read-only.
  - `desired_review` re-reads one host and returns a `ReviewView`.
  - `desired_execute` re-reads it again, and refuses unless the regenerated plan items equal
    the reviewed ones. Reviews are single-use and expire after 15 minutes.
  - SSH aliases are resolved off the async runtime so inventory hosts join their tailnet
    machines.
- **Parity:** `examples/fleet.rs` prints Runner Fleet's `--json` shapes for
  [the parity script](FLEET.md#parity-with-runner-fleet).
- **Demo:** `demo_desired.rs` is a fictional inventory and snapshot run through the same view
  builder.
