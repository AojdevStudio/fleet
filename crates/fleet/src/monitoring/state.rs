//! Per-machine transitions, evaluated only from fresh observations.

use super::{FleetAlertKind, FleetEventKind as Kind, FleetMachineAlert, FleetMachineEvent};
use crate::desired::model::is_active;
use crate::machine::{LOW_DISK_FREE_PERCENT, disk_gb, free_percent};
use crate::model::{HealthView, MachineConnection, MachineView};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const OFFLINE_DELAY: Duration = Duration::minutes(3);
/// SSH counts as unavailable after failing this long, like an offline alert, so a blip writes nothing.
const SSH_DELAY: Duration = OFFLINE_DELAY;
/// Observations further apart than this are a gap, which doesn't accrue outage time.
const OBSERVATION_GAP: Duration = Duration::seconds(60);
const DISK_DELAY: Duration = Duration::seconds(60);
/// A low-disk alert clears only this far above the threshold, so readings near it don't flap.
const DISK_RECOVERY_MARGIN_PERCENT: f64 = 2.0;

#[derive(Debug)]
pub(super) struct Change {
    pub kind: Kind,
    pub detail: String,
    pub notify: bool,
    /// The alert this change announces, for an alert or "still … after maintenance" change.
    pub announces: Option<AlertRef>,
}

/// One alert of a machine: its offline alert, or the low-disk state of one mount.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum AlertRef {
    Offline,
    Disk(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct MachineState {
    pub target: String,
    pub name: String,
    pub last_seen: Option<DateTime<Utc>>,
    pub network_at: Option<DateTime<Utc>>,
    pub online: Option<bool>,
    pub offline_since: Option<DateTime<Utc>>,
    pub offline_alert: Option<DateTime<Utc>>,
    pub offline_announced: bool,
    /// The queued notification that announces the open offline alert.
    #[serde(default)]
    pub offline_announcement: Option<String>,
    pub health_at: Option<DateTime<Utc>>,
    pub boot_id: Option<String>,
    pub ssh_available: Option<bool>,
    /// When the current run of observations without a working SSH read began. The outage itself
    /// starts at the later of this and the last working read.
    #[serde(default)]
    pub ssh_failing_since: Option<DateTime<Utc>>,
    /// The latest observation in that run. A longer gap than [`OBSERVATION_GAP`] starts a new run.
    #[serde(default)]
    pub ssh_failing_at: Option<DateTime<Utc>>,
    pub services: BTreeMap<String, String>,
    pub disks: BTreeMap<String, DiskState>,
    pub maintenance_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct DiskState {
    pub pending_since: Option<DateTime<Utc>>,
    pub active_since: Option<DateTime<Utc>>,
    pub announced: bool,
    /// The queued notification that announces this mount's open alert.
    #[serde(default)]
    pub announcement: Option<String>,
    pub at: Option<DateTime<Utc>>,
    pub free: u64,
    pub total: u64,
}

pub(super) fn target(m: &MachineView) -> String {
    m.desired
        .as_ref()
        .and_then(|d| d.host.ssh_target.clone())
        .unwrap_or_else(|| m.host.clone())
}

fn change(kind: Kind, detail: impl Into<String>, notify: bool) -> Change {
    Change {
        kind,
        detail: detail.into(),
        notify,
        announces: None,
    }
}

fn announce(kind: Kind, detail: impl Into<String>, notify: bool, alert: AlertRef) -> Change {
    Change {
        announces: Some(alert),
        ..change(kind, detail, notify)
    }
}

impl MachineState {
    pub fn muted(&self, now: DateTime<Utc>) -> bool {
        self.maintenance_until.is_some_and(|t| t > now)
    }

    /// Remember the queued notification `id` that announces `alert`.
    pub fn record_announcement(&mut self, alert: &AlertRef, id: &str) {
        match alert {
            AlertRef::Offline => self.offline_announcement = Some(id.into()),
            AlertRef::Disk(mount) => {
                if let Some(disk) = self.disks.get_mut(mount) {
                    disk.announcement = Some(id.into());
                }
            }
        }
    }

    /// Whether a queued notification announces an alert that is still open. A paused machine
    /// keeps only those, so each is shown once the pause ends.
    pub fn announces_open_alert(&self, event: &FleetMachineEvent) -> bool {
        let id = Some(event.id.as_str());
        let offline = self
            .offline_alert
            .is_some()
            .then_some(self.offline_announcement.as_deref());
        let disks: Vec<_> = self
            .disks
            .values()
            .filter(|d| d.active_since.is_some())
            .map(|d| d.announcement.as_deref())
            .collect();
        if offline == Some(id) || disks.contains(&id) {
            return true;
        }
        // An alert saved by an earlier version has no announcement id, so a queued alert
        // notification of its kind stands for it.
        let earlier_offline = offline == Some(None);
        let earlier_disk = disks.contains(&None);
        match event.kind {
            Kind::OfflineAlert => earlier_offline,
            Kind::LowDisk => earlier_disk,
            Kind::AlertsResumed => earlier_offline || earlier_disk,
            _ => false,
        }
    }

    pub fn observe(&mut self, m: &MachineView, network_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Vec<Change> {
        let mut changes = Vec::new();
        self.name.clone_from(&m.display_name);
        self.last_seen = Some(now);
        if self.maintenance_until.is_some_and(|t| t <= now) {
            self.maintenance_until = None;
            changes.push(change(
                Kind::MaintenanceEnded,
                "The one-hour maintenance pause ended. Alerts are active again.",
                false,
            ));
        }
        let muted = self.muted(now);
        self.observe_network(m, network_at, muted, &mut changes);
        // This Mac is read locally, so it has no SSH to lose or recover.
        if !m.this_mac {
            self.observe_ssh(&m.connection, now, &mut changes);
        }
        if let Some(health) = m
            .health
            .as_ref()
            .filter(|h| !h.stale && self.health_at.is_none_or(|at| h.as_of > at))
        {
            self.health_at = Some(health.as_of);
            self.observe_boot(health, &mut changes);
            self.observe_services(m, &mut changes);
            self.observe_disks(health, muted, &mut changes);
        }
        changes
    }

    fn observe_network(
        &mut self,
        m: &MachineView,
        network_at: Option<DateTime<Utc>>,
        muted: bool,
        changes: &mut Vec<Change>,
    ) {
        if let Some(at) = network_at.filter(|at| self.network_at.is_none_or(|prev| *at > prev))
            && let Some(peer) = &m.tailnet
        {
            let gap = self.network_at.is_none_or(|prev| at - prev > OBSERVATION_GAP);
            self.network_at = Some(at);
            if let Some(was_online) = self.online
                && was_online != peer.online
            {
                changes.push(change(
                    if peer.online { Kind::Online } else { Kind::Offline },
                    if peer.online {
                        "The machine is online on the tailnet again."
                    } else {
                        "The machine is offline on the tailnet. An alert follows if it stays offline for three minutes."
                    },
                    peer.online && self.offline_alert.is_some() && self.offline_announced && !muted,
                ));
            }
            self.online = Some(peer.online);
            if peer.online {
                self.offline_since = None;
                self.offline_alert = None;
                self.offline_announced = false;
                self.offline_announcement = None;
            } else {
                if gap && self.offline_alert.is_none() {
                    self.offline_since = None;
                }
                let since = *self.offline_since.get_or_insert(at);
                if at - since >= OFFLINE_DELAY && self.offline_alert.is_none() {
                    self.offline_alert = Some(since);
                    self.offline_announced = !muted;
                    changes.push(announce(
                        Kind::OfflineAlert,
                        "Offline for at least three minutes across fresh tailnet checks.",
                        !muted,
                        AlertRef::Offline,
                    ));
                } else if self.offline_alert.is_some() && !self.offline_announced && !muted {
                    self.offline_announced = true;
                    changes.push(announce(
                        Kind::AlertsResumed,
                        "The machine is still offline after maintenance.",
                        true,
                        AlertRef::Offline,
                    ));
                }
            }
        } else if network_at.is_none() {
            // A control-plane outage, app sleep or stale data cannot accrue outage time.
            self.offline_since = None;
        }
    }

    /// SSH is unavailable once its last working read is [`SSH_DELAY`] old, across observations
    /// with no gap, and recovers only from a reported outage. Neither is announced.
    fn observe_ssh(&mut self, connection: &MachineConnection, now: DateTime<Utc>, changes: &mut Vec<Change>) {
        let (available, last_worked) = match connection {
            MachineConnection::Connected { .. } => (true, None),
            MachineConnection::Stale { checked_at, .. } => (false, Some(*checked_at)),
            // An outage needs a working read before it. Without one, an error may come from the
            // inventory, such as an identity conflict, and no SSH read was ever tried.
            MachineConnection::Error { .. } if self.ssh_available.is_some() => (false, None),
            MachineConnection::Error { .. }
            | MachineConnection::Offline { .. }
            | MachineConnection::Disabled
            | MachineConnection::Pending => {
                self.ssh_failing_since = None;
                self.ssh_failing_at = None;
                return;
            }
        };
        if available {
            self.ssh_failing_since = None;
            self.ssh_failing_at = None;
            if self.ssh_available == Some(false) {
                changes.push(change(
                    Kind::SshRecovered,
                    "SSH health checks are succeeding again.",
                    false,
                ));
            }
            self.ssh_available = Some(true);
            return;
        }
        if self.ssh_failing_at.is_none_or(|at| now - at > OBSERVATION_GAP) {
            self.ssh_failing_since = None;
        }
        self.ssh_failing_at = Some(now);
        // A read can work and fail again between two observations, so the outage starts no
        // earlier than the last working read.
        let first = *self.ssh_failing_since.get_or_insert(now);
        let since = last_worked.map_or(first, |worked| first.max(worked));
        if now - since < SSH_DELAY {
            return;
        }
        if self.ssh_available != Some(false) {
            changes.push(change(
                Kind::SshUnavailable,
                "No SSH health read has worked for three minutes. Last successful values are retained.",
                false,
            ));
        }
        self.ssh_available = Some(false);
    }

    fn observe_boot(&mut self, health: &HealthView, changes: &mut Vec<Change>) {
        let Some(id) = &health.boot_id else {
            return;
        };
        if self.boot_id.as_ref().is_some_and(|old| old != id) {
            changes.push(change(
                Kind::Rebooted,
                "A different operating-system boot session was observed.",
                false,
            ));
        }
        self.boot_id = Some(id.clone());
    }

    fn observe_services(&mut self, m: &MachineView, changes: &mut Vec<Change>) {
        for runner in &m.runners {
            let Some(local) = runner.local.as_ref().filter(|r| !r.stale) else {
                continue;
            };
            let status = match local.service_state.as_str() {
                _ if !local.configured => "not configured",
                state if is_active(state) => "running",
                "unknown" => continue,
                other => other,
            };
            if let Some(old) = self.services.insert(runner.name.clone(), status.into())
                && old != status
            {
                changes.push(change(
                    Kind::RunnerServiceChanged,
                    format!("{}: {old} → {status}.", runner.name),
                    false,
                ));
            }
        }
    }

    fn observe_disks(&mut self, health: &HealthView, muted: bool, changes: &mut Vec<Change>) {
        for disk in &health.disks {
            if disk.total_bytes == 0 || disk.available_bytes > disk.total_bytes {
                continue;
            }
            let state = self.disks.entry(disk.mount_point.clone()).or_default();
            if state.at.is_none_or(|at| health.as_of - at > Duration::minutes(3)) {
                state.pending_since = None;
            }
            state.at = Some(health.as_of);
            state.free = disk.available_bytes;
            state.total = disk.total_bytes;
            let percent = free_percent(disk.available_bytes, disk.total_bytes);
            if percent < LOW_DISK_FREE_PERCENT {
                let since = *state.pending_since.get_or_insert(health.as_of);
                if health.as_of - since >= DISK_DELAY && state.active_since.is_none() {
                    state.active_since = Some(since);
                    state.announced = !muted;
                    changes.push(announce(
                        Kind::LowDisk,
                        disk_detail(&disk.mount_point, state),
                        !muted,
                        AlertRef::Disk(disk.mount_point.clone()),
                    ));
                }
            } else {
                state.pending_since = None;
                if percent >= LOW_DISK_FREE_PERCENT + DISK_RECOVERY_MARGIN_PERCENT
                    && state.active_since.take().is_some()
                {
                    changes.push(change(
                        Kind::DiskRecovered,
                        format!("Disk space recovered. {}", disk_detail(&disk.mount_point, state)),
                        state.announced && !muted,
                    ));
                    state.announced = false;
                    state.announcement = None;
                }
            }
            if state.active_since.is_some() && !state.announced && !muted {
                state.announced = true;
                changes.push(announce(
                    Kind::AlertsResumed,
                    format!(
                        "Disk space is still low after maintenance. {}",
                        disk_detail(&disk.mount_point, state)
                    ),
                    true,
                    AlertRef::Disk(disk.mount_point.clone()),
                ));
            }
        }
    }

    pub fn alerts(
        &self,
        key: &str,
        m: &MachineView,
        network_fresh: bool,
        now: DateTime<Utc>,
    ) -> Vec<FleetMachineAlert> {
        let muted = self.muted(now);
        let mut alerts = Vec::new();
        if let Some(since) = self.offline_alert {
            alerts.push(FleetMachineAlert {
                id: format!("{key}:offline"),
                machine_key: key.into(),
                machine_name: m.display_name.clone(),
                kind: FleetAlertKind::Offline,
                since,
                detail: "Offline for at least three minutes.".into(),
                mounts: Vec::new(),
                stale: !network_fresh || m.tailnet.is_none(),
                muted,
            });
        }
        // One disk alert per machine. Keep distinct capacity readings in the detail;
        // shared filesystems (such as macOS System/Data) share a single reading.
        let mut disk_groups: BTreeMap<(u64, u64), Vec<&str>> = BTreeMap::new();
        let mut disk_since = None;
        let mut disk_stale = false;
        let mut mounts = Vec::new();
        for (mount, disk) in &self.disks {
            if let Some(since) = disk.active_since {
                mounts.push(mount.clone());
                disk_stale |= m.health.as_ref().is_none_or(|h| {
                    h.stale || !h.disks.iter().any(|d| d.mount_point == *mount) || disk.at != Some(h.as_of)
                });
                disk_since = Some(disk_since.map_or(since, |old: DateTime<Utc>| old.min(since)));
                disk_groups.entry((disk.free, disk.total)).or_default().push(mount);
            }
        }
        if let Some(since) = disk_since {
            let detail = disk_groups
                .into_iter()
                .map(|((free, total), mounts)| {
                    disk_detail(
                        &mounts.join(", "),
                        &DiskState {
                            free,
                            total,
                            ..Default::default()
                        },
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            alerts.push(FleetMachineAlert {
                id: format!("{key}:disk"),
                machine_key: key.into(),
                machine_name: m.display_name.clone(),
                kind: FleetAlertKind::LowDisk,
                since,
                detail,
                mounts,
                stale: disk_stale,
                muted,
            });
        }
        alerts
    }
}

fn disk_detail(mount: &str, disk: &DiskState) -> String {
    format!(
        "{mount}: {:.1}% free ({:.1} GB of {:.1} GB).",
        free_percent(disk.free, disk.total),
        disk_gb(disk.free),
        disk_gb(disk.total)
    )
}
