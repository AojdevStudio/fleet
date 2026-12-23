//! Assembling machines. Each inventory host becomes one machine, joined with
//! its tailnet peer, SSH observations and GitHub runners. A tailnet peer no
//! host claims is only offered to Add machine, never observed.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::add_machine::TailnetDeviceView;

use crate::machine::{MachineReport, OsFamily};
use chrono::{DateTime, Utc};

use super::{GhEntry, GithubIndex, connection, runner_view};
use crate::desired::model::{FleetPlanAction, Host, Inventory, PlanItem, Platform, SshTransport, StatusRow, is_active};
use crate::desired::plan::generate_plan;
use crate::desired::state::build_status_rows;
use crate::fleet_plan::{
    DesiredRunnerRole, FleetPlanInputs, HostNode, MachineDesired, NodeMatch, RunnerDesired, host_identity_conflicts,
    reported_nodes,
};
use crate::model::*;

pub(super) struct Machines {
    pub fleet: Vec<MachineView>,
    pub devices: Vec<TailnetDeviceView>,
}

/// One inventory host before it's turned into a view.
struct Slot<'a> {
    id: String,
    peer: Option<&'a TailnetPeer>,
    /// The peer the host names, kept through an identity conflict so Add machine never offers it.
    named: Option<&'a TailnetPeer>,
    host: &'a Host,
    identity_error: Option<String>,
    this_mac: bool,
    /// The host's node is the one this app runs on, though it isn't read locally.
    self_node: bool,
}

/// The last check's status rows and plan items, by runner and by host.
pub(super) struct Checked {
    rows: HashMap<String, StatusRow>,
    pub plan: Vec<PlanItem>,
}

impl Checked {
    /// Compares the inventory with the last check, when both are available.
    pub fn build(plan: &FleetPlanInputs) -> Option<Self> {
        let inventory = plan.inventory.as_ref()?.as_ref().ok()?;
        let snapshot = plan.snapshot.as_ref()?;
        Some(Self {
            rows: build_status_rows(inventory, snapshot, None)
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.drift != "unmanaged")
                .map(|r| (r.runner.to_lowercase(), r))
                .collect(),
            plan: generate_plan(inventory, snapshot, None, None).unwrap_or_default(),
        })
    }
}

/// Inputs shared by every machine in one derivation.
struct DeriveCtx<'a> {
    obs: &'a Observations,
    plan: &'a FleetPlanInputs,
    inventory: &'a Inventory,
    checked: Option<&'a Checked>,
    gh: &'a GithubIndex,
    /// GitHub runner key -> the host its labels name ([`label_owners`]).
    owners: &'a HashMap<String, &'a str>,
    now: DateTime<Utc>,
}

/// A machine's latest SSH read, and whether it is current.
struct Observed<'a> {
    report: Option<&'a Timed<MachineReport>>,
    connected: bool,
}

pub(super) fn assemble(
    config: &AppConfig,
    obs: &Observations,
    plan: &FleetPlanInputs,
    checked: Option<&Checked>,
    gh: &GithubIndex,
    matched: &mut HashSet<String>,
    now: DateTime<Utc>,
) -> Machines {
    let snapshot = obs.tailscale.last_good().map(|t| &t.value);
    let self_node = snapshot.and_then(|s| s.self_node_id.as_deref());
    let peers: Vec<TailnetPeer> = snapshot
        .map(|s| {
            s.peers
                .iter()
                .filter(|p| Some(p.node_id.as_str()) != self_node)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    // Without a loaded inventory nothing says which devices are already in it.
    let Some(inventory) = plan.inventory.as_ref().and_then(|r| r.as_ref().ok()) else {
        return Machines {
            fleet: Vec::new(),
            devices: Vec::new(),
        };
    };
    let owners = label_owners(inventory, gh);
    let ctx = DeriveCtx {
        obs,
        plan,
        inventory,
        checked,
        gh,
        owners: &owners,
        now,
    };

    let self_names = snapshot.map(|s| s.self_names.clone()).unwrap_or_default();
    let reported = reported_nodes(inventory, &obs.machines);
    let nodes = NodeMatch {
        peers: &peers,
        self_node_id: self_node,
        self_names: &self_names,
        reported: &reported,
    };
    let slots = slots(&nodes, inventory, plan);
    let rows: Vec<_> = slots.iter().map(|s| (s.host, s.named)).collect();
    // Machine rows keep the last good peer data, but a failed poll lists no device as current.
    // Without MagicDNS an entry has no target that both transports can reach, so none is offered.
    let devices = if obs.tailscale.current().is_some_and(|t| t.value.magic_dns) {
        crate::add_machine::tailnet_devices(&peers, inventory, &plan.ssh_hosts, &rows, now)
    } else {
        Vec::new()
    };
    let mut fleet = Vec::new();
    for slot in &slots {
        let mut view = machine_view(slot, &ctx, matched);
        let key = view.preferences_key();
        if let Some(preferences) = config
            .machine_preferences
            .get(&key)
            .or_else(|| config.machine_preferences.get(&view.id))
        {
            if let Some(name) = &preferences.display_name {
                view.display_name.clone_from(name);
            }
            view.description.clone_from(&preferences.description);
        }
        fleet.push(view);
    }
    fleet.sort_by_key(|m| (m.display_name.to_lowercase(), m.id.clone()));
    Machines { fleet, devices }
}

/// Which inventory host each GitHub runner's labels name, by runner key. Labels compare without case.
///
/// - `host-<id>` names that host, in every watched account. A host needs no `labels` for it, as for
///   a VM watched only for SSH health whose runner was registered by hand.
/// - A `host-*` alias a host lists names that host too.
/// - A label two hosts claim (IDs that differ only in case, an alias both list, or another host's ID
///   a host lists) names neither, and a runner whose labels name two hosts names none, so inventory
///   order never decides.
/// - The runner a declared name finds stays with the host that declares it, and a runner-up runner
///   stays with its pool, whether or not its place is shown, so neither moves by label.
fn label_owners<'a>(inventory: &'a Inventory, gh: &GithubIndex) -> HashMap<String, &'a str> {
    // Label -> its host, or `None` when two hosts claim it.
    fn claim<'a>(claims: &mut HashMap<String, Option<&'a str>>, label: String, id: &'a str) {
        claims
            .entry(label)
            .and_modify(|owner| {
                if *owner != Some(id) {
                    *owner = None;
                }
            })
            .or_insert(Some(id));
    }
    let mut claims = HashMap::new();
    for host in &inventory.hosts {
        claim(&mut claims, format!("host-{}", host.id.to_lowercase()), &host.id);
    }
    for host in &inventory.hosts {
        for label in host.labels.iter().map(|l| l.to_lowercase()) {
            if label.starts_with("host-") {
                claim(&mut claims, label, &host.id);
            }
        }
    }
    let org = inventory.organization.name.to_lowercase();
    let declared: HashSet<&str> = inventory
        .hosts
        .iter()
        .flat_map(Host::runner_names)
        .filter_map(|name| gh.find(&org, name))
        .map(|e| e.key.as_str())
        .collect();
    gh.runners
        .iter()
        .filter(|e| !declared.contains(e.key.as_str()))
        .filter(|e| crate::runner_up::place_id(&e.runner.name).is_none())
        .filter_map(|e| {
            let named: HashSet<&str> = e
                .runner
                .labels
                .iter()
                .filter_map(|l| claims.get(&l.to_lowercase()).copied().flatten())
                .collect();
            let mut named = named.into_iter();
            match (named.next(), named.next()) {
                (Some(id), None) => Some((e.key.clone(), id)),
                _ => None,
            }
        })
        .collect()
}

/// One slot per inventory host, matched to its tailnet peer.
/// A host that is this Mac gets no tailnet peer.
fn slots<'a>(nodes: &NodeMatch<'a>, inventory: &'a Inventory, plan: &FleetPlanInputs) -> Vec<Slot<'a>> {
    let mut slots: Vec<Slot<'a>> = Vec::new();

    for host in &inventory.hosts {
        let resolved = host
            .ssh_target
            .as_deref()
            .and_then(|t| plan.ssh_hosts.get(t))
            .map(String::as_str);
        let this_mac = plan.this_mac_hosts.contains(&host.id);
        // An entry at this Mac's tailnet node is no remote peer, even one that shares its short name.
        let node = if this_mac {
            HostNode::ThisMac
        } else {
            nodes.host_node(host, resolved)
        };
        let peer = match node {
            HostNode::Peer(peer) => Some(peer),
            HostNode::ThisMac | HostNode::Unmatched => None,
        };
        slots.push(Slot {
            id: peer.map_or_else(|| inventory_machine_key(&host.id), |p| tailnet_machine_key(&p.node_id)),
            peer,
            named: peer,
            host,
            identity_error: None,
            this_mac,
            self_node: node == HostNode::ThisMac,
        });
    }

    let conflicts = host_identity_conflicts(inventory, &plan.ssh_hosts, nodes, &plan.this_mac_hosts);
    for slot in &mut slots {
        if let Some(error) = conflicts.get(&slot.host.id) {
            slot.identity_error = Some(error.clone());
            slot.id = inventory_machine_key(&slot.host.id);
            // Shared peer facts and preferences cannot identify either inventory host.
            slot.peer = None;
        }
    }
    slots
}

fn machine_view(slot: &Slot<'_>, ctx: &DeriveCtx<'_>, matched: &mut HashSet<String>) -> MachineView {
    let observation = observation(slot, ctx.obs);
    let report = observation.and_then(|o| o.report.last_good());
    let tailnet_status = tailnet_status(slot, &ctx.plan.ssh_hosts, report.map(|r| &r.value), ctx.obs);
    // Only a fresh tailnet read for a host reached over the tailnet marks SSH offline.
    // LAN SSH hosts keep their SSH result during a tailnet outage, and failed tailnet polls stay cached.
    let connection_peer = match tailnet_status {
        MachineTailnetStatus::Peer {
            ssh_over_tailnet: true,
            stale: false,
        } => slot.peer,
        _ => None,
    };
    let observed_connection = connection(connection_peer, observation, ctx.now);
    let observed = Observed {
        report,
        connected: matches!(observed_connection, MachineConnection::Connected { .. }),
    };
    let connection = if let Some(error) = &slot.identity_error {
        MachineConnection::Error { detail: error.clone() }
    } else if !slot.host.enabled {
        MachineConnection::Disabled
    } else {
        observed_connection
    };
    let fresh = matches!(connection, MachineConnection::Connected { .. });

    let health = report.map(|r| {
        let v = &r.value;
        HealthView {
            as_of: r.at,
            stale: !fresh,
            cpu_percent: v.cpu_percent,
            load_average: v.load_average,
            logical_cores: v.logical_cores,
            memory_total_bytes: v.memory_total_bytes,
            memory_available_bytes: v.memory_available_bytes,
            disks: v.disks.clone(),
            uptime_secs: v.uptime_secs,
            boot_id: v.boot_id.clone(),
        }
    });

    let mut runners = inventory_runners(slot, ctx, &observed, matched);
    let mut desired = machine_desired(slot.host, ctx.plan, ctx.checked);
    if let Some(error) = &slot.identity_error {
        desired.error = Some(error.clone());
        desired.pending_changes = 0;
        for item in &mut desired.plan {
            item.blocked = true;
            item.reason.clone_from(error);
        }
        for runner in &mut runners {
            if let Some(desired) = &mut runner.desired {
                desired.status = None;
                for item in &mut desired.plan {
                    item.blocked = true;
                    item.reason.clone_from(error);
                }
            }
        }
    }
    runners.sort_by_key(|r| (r.name.to_lowercase(), r.key.clone()));

    // Cirro shows only from a current read. Otherwise it is unknown, with the reason the
    // machine's connection gives, never an old version shown as current.
    let recording = crate::recording::recording_view(
        slot.host.slopalytics,
        &ctx.obs.slopalytics,
        match &connection {
            MachineConnection::Connected { .. } => report.map(|r| Ok(&r.value.cirro)),
            MachineConnection::Stale { reason, .. } => Some(Err(reason.as_str())),
            MachineConnection::Error { detail } => Some(Err(detail.as_str())),
            MachineConnection::Offline { .. } => Some(Err("The machine is offline on the tailnet.")),
            MachineConnection::Disabled => Some(Err("Checks are off for this machine in the inventory.")),
            MachineConnection::Pending => None,
        },
        ctx.now,
    );

    MachineView {
        id: slot.id.clone(),
        description: None,
        display_name: slot.host.id.clone(),
        host: slot
            .host
            .ssh_target
            .clone()
            .or_else(|| slot.peer.map(TailnetPeer::address))
            .unwrap_or_default(),
        os: Some(
            report
                .map(|r| r.value.os)
                .or_else(|| slot.peer.map(|p| OsFamily::from_tailnet(&p.os)))
                .unwrap_or_else(|| slot.host.platform.into()),
        ),
        os_version: report.and_then(|r| r.value.os_version.clone()),
        tailnet: slot.peer.cloned(),
        tailnet_status,
        this_mac: slot.this_mac,
        connection,
        health,
        diagnostics: report.map(|r| crate::machine_diagnostics::MachineDiagnostics {
            as_of: r.at,
            stale: !fresh,
            checks: crate::machine_diagnostics::evaluate(&r.value, Some(slot.host)),
        }),
        recording,
        monitoring: crate::monitoring::FleetMachineMonitoring::default(),
        runners,
        warnings: report.map(|r| r.value.warnings.clone()).unwrap_or_default(),
        desired: Some(desired),
        kind: slot.host.kind,
    }
}

/// How the machine shows on the tailnet. Live state comes only from the current tailnet read.
fn tailnet_status(
    slot: &Slot<'_>,
    ssh_hosts: &BTreeMap<String, String>,
    report: Option<&MachineReport>,
    obs: &Observations,
) -> MachineTailnetStatus {
    if let Some(peer) = slot.peer {
        // A dotless name resolves through the MagicDNS search domain only while MagicDNS is on.
        let magic_dns = obs.tailscale.last_good().is_some_and(|t| t.value.magic_dns);
        let label = peer.dns_name.as_deref().and_then(|d| d.split('.').next());
        let short_magic_dns = magic_dns
            && slot
                .host
                .ssh_target
                .as_deref()
                .map(|t| ssh_hosts.get(t).map_or(t, String::as_str))
                .and_then(|t| t.rsplit('@').next())
                .is_some_and(|name| !name.contains('.') && label.is_some_and(|l| l.eq_ignore_ascii_case(name)));
        return MachineTailnetStatus::Peer {
            ssh_over_tailnet: slot.host.ssh_transport == SshTransport::Tailscale
                || short_magic_dns
                || crate::add_machine::ssh_reaches_peer(slot.host, ssh_hosts, peer),
            stale: obs.tailscale.current().is_none(),
        };
    }
    if slot.self_node {
        return MachineTailnetStatus::ThisMac {
            online: obs.tailscale.current().and_then(|t| t.value.local_online),
        };
    }
    // A complete read fills `diagnostics`. Like a reported node, the install is a cached fact.
    let without_tailscale = report.is_some_and(|r| {
        !r.diagnostics.is_empty()
            && r.diagnostics
                .get("tailscale_cli")
                .is_none_or(|cli| cli.trim().is_empty())
    });
    if without_tailscale {
        MachineTailnetStatus::NotInstalled
    } else {
        MachineTailnetStatus::NotFound
    }
}

fn observation<'a>(slot: &Slot<'_>, obs: &'a Observations) -> Option<&'a MachineObservation> {
    if slot.identity_error.is_some() {
        return None;
    }
    obs.machines
        .get(&inventory_machine_key(&slot.host.id))
        .filter(|o| o.target == *slot.host)
}

/// Declared runners (and the legacy runners they replace) and the GitHub runners
/// whose labels name this host ([`label_owners`]).
fn inventory_runners(
    slot: &Slot<'_>,
    ctx: &DeriveCtx<'_>,
    observed: &Observed<'_>,
    matched: &mut HashSet<String>,
) -> Vec<RunnerView> {
    let DeriveCtx {
        plan,
        inventory,
        checked,
        gh,
        owners,
        now,
        ..
    } = *ctx;
    let host = slot.host;
    let mut runners: Vec<RunnerView> = Vec::new();
    let org = inventory.organization.name.to_lowercase();
    let Observed { report, connected } = *observed;
    let local = |name: &str| {
        if slot.identity_error.is_some() {
            return None;
        }
        if let Some(report) = report
            && plan.host_checked_at.get(&host.id).is_none_or(|at| report.at >= *at)
        {
            report.value.runners.get(name).map(|r| (r, report.at, !connected))
        } else {
            plan.snapshot
                .as_ref()
                .and_then(|s| s.local.get(name))
                .zip(plan.host_checked_at.get(&host.id))
                .map(|(r, at)| {
                    (
                        r,
                        *at,
                        now - *at > super::SSH_STALE_AFTER
                            || plan
                                .snapshot
                                .as_ref()
                                .is_some_and(|s| s.host_errors.contains_key(&host.id)),
                    )
                })
        }
    };
    let mut declared: Vec<(String, DesiredRunnerRole, Vec<String>)> = Vec::new();
    for runner in &host.runners {
        let role = if runner.decommission {
            DesiredRunnerRole::Decommission
        } else {
            DesiredRunnerRole::Declared
        };
        declared.push((runner.name.clone(), role, host.labels_for(runner)));
        if let Some(old) = &runner.replaces {
            declared.push((
                old.name.clone(),
                DesiredRunnerRole::Legacy {
                    replaced_by: runner.name.clone(),
                },
                Vec::new(),
            ));
        }
    }

    for (name, role, labels) in declared {
        let desired = runner_desired(host, &name, role.clone(), labels, checked);
        if let Some(existing) = runners.iter_mut().find(|r| r.name.eq_ignore_ascii_case(&name)) {
            existing.desired = Some(desired);
            continue;
        }
        let live = gh.find(&org, &name).filter(|e| !matched.contains(&e.key));
        // Without live GitHub data (e.g. the org isn't added to the app), what
        // the last check read from GitHub, marked stale by its age.
        let checked = live
            .is_none()
            .then(|| checked_github(plan, &org, &name, host, now))
            .flatten();
        let gh_entry = live.or(checked.as_ref());
        let configured = local(&name).is_some_and(|(l, _, _)| l.configured);
        // Retired legacy runners and finished decommissions have nothing left to show.
        let gone = gh_entry.is_none() && !configured;
        if gone && !matches!(role, DesiredRunnerRole::Declared) {
            continue;
        }
        if let Some(e) = live {
            matched.insert(e.key.clone());
        }
        let key = gh_entry.map_or_else(|| format!("inv:{}:{name}", host.id), |e| e.key.clone());
        let mut view = runner_view(key, Some(slot.id.as_str()), gh_entry, local(&name), gh);
        view.name = name;
        view.org.get_or_insert_with(|| org.clone());
        if desired.watched {
            describe_watched(&mut view);
        }
        view.desired = Some(desired);
        runners.push(view);
    }

    if slot.identity_error.is_some() {
        return runners;
    }
    let labelled: Vec<_> = gh
        .runners
        .iter()
        .filter(|e| !matched.contains(&e.key) && owners.get(&e.key) == Some(&host.id.as_str()))
        .collect();
    for e in labelled {
        matched.insert(e.key.clone());
        let mut view = runner_view(e.key.clone(), Some(slot.id.as_str()), Some(e), None, gh);
        // The last check has rows only for runners the inventory declares. A runner linked by label
        // that shares one's name, in another repository or account, must not show its results.
        view.desired = Some(runner_desired(
            host,
            &e.runner.name,
            DesiredRunnerRole::Undeclared,
            Vec::new(),
            None,
        ));
        runners.push(view);
    }
    runners
}

/// Fleet reads a watched runner's system service and never its directory, so its row says only that.
/// The wording also selects the advice (`issues::rules::runner_warnings`), which never says to start it.
fn describe_watched(view: &mut RunnerView) {
    let Some(local) = view.local.as_ref().filter(|l| !l.stale) else {
        return;
    };
    let problem = if !local.configured {
        // A service that isn't loaded can still be installed.
        view.installed = Tri::Unknown;
        "is not loaded"
    } else if local.service_state == "unknown" {
        view.installed = Tri::Unknown;
        "couldn't be read"
    } else if is_active(&local.service_state) {
        return;
    } else {
        "is not running"
    };
    view.warnings = vec![format!("{} {problem} on the machine.", crate::issues::WATCHED_WARNING)];
}

/// A GitHub entry from the last desired-state check, for a runner the live
/// GitHub data doesn't list.
fn checked_github(plan: &FleetPlanInputs, org: &str, name: &str, host: &Host, now: DateTime<Utc>) -> Option<GhEntry> {
    let runner = plan.snapshot.as_ref()?.github.get(name)?;
    let at = plan.checked_at?;
    let runner = GhRunner {
        id: u64::try_from(runner.id).ok()?,
        name: runner.name.clone(),
        os: match host.platform {
            Platform::DarwinArm64 => "macOS",
            Platform::WindowsArm64 | Platform::WindowsX64 => "Windows",
            Platform::LinuxX64 | Platform::LinuxArm64 => "Linux",
        }
        .into(),
        status: runner.status.clone(),
        busy: runner.busy,
        labels: runner.labels.iter().cloned().collect(),
        ephemeral: None,
        version: None,
        runner_group_id: None,
        repository: runner.repository.clone(),
    };
    Some(GhEntry {
        key: super::github_runner_key(org, &runner),
        org: org.to_string(),
        runner,
        at,
        stale: now - at > super::GITHUB_STALE_AFTER,
        idle_since: None,
    })
}

fn runner_desired(
    host: &Host,
    name: &str,
    role: DesiredRunnerRole,
    desired_labels: Vec<String>,
    checked: Option<&Checked>,
) -> RunnerDesired {
    RunnerDesired {
        host_id: host.id.clone(),
        role,
        desired_labels,
        watched: host
            .runners
            .iter()
            .any(|r| r.system_service.is_some() && r.name.eq_ignore_ascii_case(name)),
        status: checked.and_then(|c| c.rows.get(&name.to_lowercase()).cloned()),
        plan: checked
            .map(|c| {
                c.plan
                    .iter()
                    .filter(|i| i.host == host.id && i.runner.eq_ignore_ascii_case(name))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn machine_desired(host: &Host, plan: &FleetPlanInputs, checked: Option<&Checked>) -> MachineDesired {
    let items: Vec<PlanItem> = checked
        .map(|c| c.plan.iter().filter(|i| i.host == host.id).cloned().collect())
        .unwrap_or_default();
    let doctor = plan.doctor.as_ref();
    MachineDesired {
        host: host.clone(),
        pending_changes: count_u32(
            items
                .iter()
                .filter(|i| !i.blocked && i.action != FleetPlanAction::NoChange)
                .count(),
        ),
        plan: items,
        error: plan
            .snapshot
            .as_ref()
            .and_then(|s| s.host_errors.get(&host.id).cloned()),
        checked_at: plan.host_checked_at.get(&host.id).copied(),
        checks: doctor
            .map(|d| d.checks.iter().filter(|c| c.host == host.id).cloned().collect())
            .unwrap_or_default(),
        checks_at: doctor
            .filter(|d| d.checks.iter().any(|c| c.host == host.id))
            .map(|d| d.checked_at),
        // `tailscale ssh` never reads the OpenSSH configuration that names the jump.
        ssh_jump: (host.ssh_transport == SshTransport::Openssh)
            .then(|| host.ssh_target.as_ref().and_then(|t| plan.ssh_jumps.get(t)).cloned())
            .flatten(),
    }
}
