//! Desired state as the UI sees it: what the inventory says about a machine
//! or runner, how that compares with the last check, and the state of checks
//! and changes. Pure data; `derive_machines` fills it in.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::desired::model::{DoctorCheck, FleetSnapshot, Host, Inventory, Organization, PlanItem, StatusRow};
use crate::machine::MachineReport;
use crate::model::{MachineObservation, TailnetPeer, inventory_machine_key};

/// A change the user can review and run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ChangeRequest {
    /// Install/reconcile one host's runners.
    Apply {
        host: String,
        runner: Option<String>,
    },
    /// Retire the legacy runner `runner` replaces.
    Retire {
        host: String,
        runner: String,
    },
    Decommission {
        host: String,
        runner: String,
    },
    Restart {
        runner: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub enum OperationStatus {
    Running,
    Succeeded,
    Failed,
}

/// The current or last change that ran.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct OperationView {
    pub title: String,
    pub request: ChangeRequest,
    pub status: OperationStatus,
    pub messages: Vec<String>,
    pub error: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// The last host checks (Runner Fleet's `doctor`).
#[derive(Debug, Clone, PartialEq)]
pub struct DoctorView {
    /// The one host checked, or `None` for all of them.
    pub host: Option<String>,
    pub checks: Vec<DoctorCheck>,
    pub error: Option<String>,
    pub checked_at: DateTime<Utc>,
}

/// What the inventory declares for a machine, and how it compares.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct MachineDesired {
    pub host: Host,
    /// Plan items for this host's runners, from the last check.
    pub plan: Vec<PlanItem>,
    /// Items an apply would carry out.
    pub pending_changes: u32,
    /// Why the last check couldn't read this host.
    pub error: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
    /// This host's rows from the last host checks.
    pub checks: Vec<DoctorCheck>,
    pub checks_at: Option<DateTime<Utc>>,
    /// The jump host SSH goes through to reach this machine, as the SSH configuration names it.
    pub ssh_jump: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum DesiredRunnerRole {
    /// An inventory runner.
    Declared,
    /// The legacy runner an inventory runner replaces.
    Legacy { replaced_by: String },
    /// Declared `decommission = true`.
    Decommission,
    /// On this machine, but not in the inventory.
    Undeclared,
}

/// What the inventory says about one runner, and how it compares.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct RunnerDesired {
    pub host_id: String,
    pub role: DesiredRunnerRole,
    /// Labels the inventory gives it (empty unless declared).
    pub desired_labels: Vec<String>,
    /// It runs as a system service that Fleet only watches, so no change or log read is offered.
    #[serde(default)]
    pub watched: bool,
    /// Its row from the last check.
    pub status: Option<StatusRow>,
    /// Plan items for this runner from the last check.
    pub plan: Vec<PlanItem>,
}

/// Fleet-wide desired-state status.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetPlanStatus {
    pub inventory_path: String,
    pub inventory_error: Option<String>,
    pub organization: Option<Organization>,
    pub github_error: Option<String>,
    pub policy_errors: Vec<String>,
    /// Plan items that aren't about one host (runner group policy).
    pub control: Vec<PlanItem>,
    /// When GitHub was last checked; host probe times are independent.
    pub checked_at: Option<DateTime<Utc>>,
    pub refreshing: bool,
    /// Fleet-wide rows of the last host checks (GitHub auth, inventory).
    pub control_checks: Vec<DoctorCheck>,
    pub checks_at: Option<DateTime<Utc>>,
    pub checks_error: Option<String>,
    pub doctor_running: bool,
    pub operation: Option<OperationView>,
}

/// Everything `derive` needs about desired state. Not sent to the UI.
#[derive(Debug, Clone, Default)]
pub struct FleetPlanInputs {
    pub inventory_path: String,
    /// `None` until an inventory has been read.
    pub inventory: Option<Result<Inventory, String>>,
    pub snapshot: Option<FleetSnapshot>,
    /// GitHub freshness; local runner data uses `host_checked_at` exclusively.
    pub checked_at: Option<DateTime<Utc>>,
    pub host_checked_at: BTreeMap<String, DateTime<Utc>>,
    /// SSH target → the hostname SSH resolves it to.
    pub ssh_hosts: BTreeMap<String, String>,
    /// SSH target → the first jump host SSH goes through to reach it.
    pub ssh_jumps: BTreeMap<String, String>,
    /// Inventory hosts that are this Mac ([`crate::this_mac::hosts`]).
    pub this_mac_hosts: BTreeSet<String>,
    pub doctor: Option<DoctorView>,
    pub refreshing: bool,
    pub doctor_running: bool,
    pub operation: Option<OperationView>,
}

/// The tailnet node a machine reported for itself in its last complete read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportedNode {
    pub node_id: Option<String>,
    /// MagicDNS name without the final dot.
    pub dns_name: Option<String>,
}

impl ReportedNode {
    fn from_report(report: &MachineReport) -> Option<Self> {
        let fact = |key: &str| {
            report
                .diagnostics
                .get(key)
                .map(|v| v.trim().trim_end_matches('.'))
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        let node = Self {
            node_id: fact("tailscale_node_id"),
            dns_name: fact("tailscale_dns_name"),
        };
        (node != Self::default()).then_some(node)
    }
}

/// Each inventory host's [`ReportedNode`] from its last good read of the same host configuration.
///
/// This is a cached-identity guard (see `Polled<T>` in AGENTS.md): it only says which node a host
/// is. Whether that node is online, and when it was last seen, still comes from the tailnet read.
pub fn reported_nodes(
    inventory: &Inventory,
    machines: &BTreeMap<String, MachineObservation>,
) -> BTreeMap<String, ReportedNode> {
    inventory
        .hosts
        .iter()
        .filter_map(|host| {
            let observation = machines
                .get(&inventory_machine_key(&host.id))
                .filter(|o| o.target == *host)?;
            let node = ReportedNode::from_report(&observation.report.last_good()?.value)?;
            Some((host.id.clone(), node))
        })
        .collect()
}

/// Everything that decides which tailnet node an inventory host is.
#[derive(Debug, Clone, Copy)]
pub struct NodeMatch<'a> {
    /// Remote peers, never this Mac's own node.
    pub peers: &'a [TailnetPeer],
    pub self_node_id: Option<&'a str>,
    /// [`crate::model::TailnetSnapshot::self_names`].
    pub self_names: &'a BTreeSet<String>,
    /// Host ID → the node it reported ([`reported_nodes`]).
    pub reported: &'a BTreeMap<String, ReportedNode>,
}

/// Which tailnet node an inventory host is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HostNode<'a> {
    Peer(&'a TailnetPeer),
    /// The node this app runs on.
    ThisMac,
    Unmatched,
}

impl<'a> NodeMatch<'a> {
    /// The host's node, by the first rule that names one:
    /// 1. The inventory's `tailnet` value. When set, it alone decides.
    /// 2. The SSH destination: this Mac's tailnet name or IP, then [`peer_for_host`].
    /// 3. The node the machine reported for itself, by node ID, then by MagicDNS name.
    pub fn host_node(&self, host: &Host, ssh_hostname: Option<&str>) -> HostNode<'a> {
        let is_self_id = |id: &str| self.self_node_id == Some(id);
        let is_self_name = |name: &str| {
            self.self_names
                .contains(&name.trim_end_matches('.').to_ascii_lowercase())
        };
        let found = |peer: Option<&'a TailnetPeer>| peer.map_or(HostNode::Unmatched, HostNode::Peer);
        if let Some(name) = host.tailnet.as_deref() {
            if is_self_id(name) || is_self_name(name) {
                return HostNode::ThisMac;
            }
            let by_id = self.peers.iter().find(|p| p.node_id == name);
            return found(by_id.or_else(|| peer_named(&name.trim_end_matches('.').to_ascii_lowercase(), self.peers)));
        }
        if is_self_destination(host, ssh_hostname, self.self_names) {
            return HostNode::ThisMac;
        }
        if let Some(peer) = peer_for_host(host, ssh_hostname, self.peers) {
            return HostNode::Peer(peer);
        }
        self.reported_node(host)
    }

    /// The tailnet node the machine reported for itself in its last good SSH check,
    /// matched by exact node ID first, then by exact MagicDNS name.
    pub fn reported_node(&self, host: &Host) -> HostNode<'a> {
        let is_self_id = |id: &str| self.self_node_id == Some(id);
        let is_self_name = |name: &str| {
            self.self_names
                .contains(&name.trim_end_matches('.').to_ascii_lowercase())
        };
        let Some(reported) = self.reported.get(&host.id) else {
            return HostNode::Unmatched;
        };
        if let Some(id) = reported.node_id.as_deref() {
            if is_self_id(id) {
                return HostNode::ThisMac;
            }
            if let Some(peer) = self.peers.iter().find(|p| p.node_id == id) {
                return HostNode::Peer(peer);
            }
        }
        let Some(dns) = reported.dns_name.as_deref() else {
            return HostNode::Unmatched;
        };
        if is_self_name(dns) {
            return HostNode::ThisMac;
        }
        self.peers
            .iter()
            .find(|p| p.dns_name.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(dns)))
            .map_or(HostNode::Unmatched, HostNode::Peer)
    }
}

/// The tailnet machine an inventory host's SSH target names. `ssh_hostname`
/// is what SSH resolves the target to (`ssh -G`), which matters for aliases
/// like `mini` → `mac-mini.<tailnet>.ts.net`.
pub fn peer_for_host<'a>(host: &Host, ssh_hostname: Option<&str>, peers: &'a [TailnetPeer]) -> Option<&'a TailnetPeer> {
    let target = host.ssh_target.as_deref()?;
    let written = target.rsplit('@').next()?;
    ssh_hostname
        .into_iter()
        .chain([written])
        .find_map(|name| peer_named(&name.to_ascii_lowercase(), peers))
}

fn peer_named<'a>(name: &str, peers: &'a [TailnetPeer]) -> Option<&'a TailnetPeer> {
    let short = name.split('.').next().unwrap_or(name);
    peers
        .iter()
        .find(|p| p.dns_name.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(name)))
        .or_else(|| peers.iter().find(|p| p.ips.iter().any(|ip| ip == name)))
        .or_else(|| {
            peers.iter().find(|p| {
                p.hostname.eq_ignore_ascii_case(short)
                    || p.dns_name
                        .as_deref()
                        .and_then(|d| d.split('.').next())
                        .is_some_and(|d| d.eq_ignore_ascii_case(short))
            })
        })
}

/// Whether the host's SSH destination is exactly this Mac's tailnet name or IP
/// ([`crate::model::TailnetSnapshot::self_names`]). The `ssh -G` hostname decides when it is known.
pub fn is_self_destination(host: &Host, ssh_hostname: Option<&str>, self_names: &BTreeSet<String>) -> bool {
    ssh_hostname
        .or_else(|| host.ssh_target.as_deref().and_then(|target| target.rsplit('@').next()))
        .is_some_and(|name| self_names.contains(&name.trim_end_matches('.').to_ascii_lowercase()))
}

/// Hosts that share a tailnet node or SSH destination must not own independent execution targets.
/// Two hosts that are both this Mac conflict too: a host in `this_mac_hosts`, and a host
/// whose [`NodeMatch::host_node`] is this Mac.
pub fn host_identity_conflicts(
    inventory: &Inventory,
    ssh_hosts: &BTreeMap<String, String>,
    nodes: &NodeMatch<'_>,
    this_mac_hosts: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let mut owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for host in &inventory.hosts {
        let resolved = host.ssh_target.as_ref().and_then(|target| ssh_hosts.get(target));
        let hostnames: Vec<String> = host
            .ssh_target
            .as_deref()
            .into_iter()
            .chain(resolved.map(String::as_str))
            .map(|target| {
                target
                    .rsplit('@')
                    .next()
                    .unwrap_or(target)
                    .trim_end_matches('.')
                    .to_ascii_lowercase()
            })
            .collect();
        if this_mac_hosts.contains(&host.id) {
            owners
                .entry("this-mac".to_string())
                .or_default()
                .insert(host.id.clone());
        }
        let resolved_str = resolved.map(String::as_str);
        for node in [
            nodes.host_node(host, resolved_str),
            if is_self_destination(host, resolved_str, nodes.self_names) {
                HostNode::ThisMac
            } else {
                peer_for_host(host, resolved_str, nodes.peers).map_or(HostNode::Unmatched, HostNode::Peer)
            },
            nodes.reported_node(host),
        ] {
            let owner = match node {
                HostNode::ThisMac => Some("this-mac".to_string()),
                HostNode::Peer(peer) => Some(format!("peer:{}", peer.node_id)),
                HostNode::Unmatched => None,
            };
            if let Some(owner) = owner {
                owners.entry(owner).or_default().insert(host.id.clone());
            }
        }
        if let Some(reported) = nodes.reported.get(&host.id) {
            if let Some(id) = reported.node_id.as_deref() {
                let key = if nodes.self_node_id == Some(id) {
                    "this-mac".to_string()
                } else {
                    format!("peer:{id}")
                };
                owners.entry(key).or_default().insert(host.id.clone());
            }
            if let Some(dns) = reported.dns_name.as_deref() {
                let norm = dns.trim_end_matches('.').to_ascii_lowercase();
                if !norm.is_empty() {
                    let key = if nodes.self_names.contains(&norm) {
                        "this-mac".to_string()
                    } else {
                        format!("reported-dns:{norm}")
                    };
                    owners.entry(key).or_default().insert(host.id.clone());
                }
            }
        }
        for hostname in hostnames {
            owners
                .entry(format!("ssh:{hostname}"))
                .or_default()
                .insert(host.id.clone());
        }
    }
    let mut conflicts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for ids in owners.values().filter(|ids| ids.len() > 1) {
        for id in ids {
            conflicts.entry(id.clone()).or_default().extend(ids.iter().cloned());
        }
    }
    conflicts.into_iter().map(|(id, owners)| {
        let hosts = owners.into_iter().collect::<Vec<_>>().join(", ");
        (id, format!("Inventory hosts {hosts} share the same machine or SSH destination. Give each machine one inventory host before making changes."))
    }).collect()
}
