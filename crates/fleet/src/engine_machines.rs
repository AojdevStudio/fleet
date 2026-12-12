//! Bounded SSH polling, keeping the last successful read beside failures.

use std::sync::Arc;

use chrono::Utc;
use futures::{StreamExt, stream};

use super::{Engine, EngineError, deadline};
use crate::machine::MachineSource;
use crate::model::{
    MachineObservation, MachinePreferences, MachineTailnetStatus, Polled, Timed, inventory_machine_key,
};
use crate::sync::RwLockExt;

impl Engine {
    /// Save personal labels without changing machine identity or SSH configuration.
    pub fn set_machine_preferences(&self, id: &str, display_name: &str, description: &str) -> Result<(), EngineError> {
        if self.config().demo_mode {
            return Err(EngineError::Invalid(
                "Turn off demo data to label your machines.".into(),
            ));
        }
        let display_name = display_name.trim();
        let description = description.trim();
        if display_name.chars().count() > 120 || display_name.chars().any(char::is_control) {
            return Err(EngineError::Invalid(
                "Use a display name of up to 120 characters on one line.".into(),
            ));
        }
        if description.chars().count() > 2000 {
            return Err(EngineError::Invalid(
                "Use a description of up to 2,000 characters.".into(),
            ));
        }
        let view = self.view();
        let machine =
            view.machines.into_iter().find(|m| m.id == id).ok_or_else(|| {
                EngineError::NotFound("This machine is no longer listed. Refresh and try again.".into())
            })?;
        let key = machine.preferences_key();
        let preferences = MachinePreferences {
            display_name: (!display_name.is_empty()).then(|| display_name.to_string()),
            description: (!description.is_empty()).then(|| description.to_string()),
        };
        self.update_config(|config| {
            // A peer may have gained an inventory entry since its first label.
            config.machine_preferences.remove(&machine.id);
            if preferences == MachinePreferences::default() {
                config.machine_preferences.remove(&key);
            } else {
                config.machine_preferences.insert(key, preferences);
            }
        })
    }

    /// Replace SSH collection with a deterministic boundary in tests.
    pub fn with_machine_source(mut self, source: Arc<dyn MachineSource>) -> Self {
        self.machine_source = source;
        self
    }

    /// Replace the local runner for the host that is this Mac (tests).
    pub fn with_this_mac_source(mut self, source: Arc<dyn crate::this_mac::LocalSource>) -> Self {
        self.this_mac = source;
        self
    }

    /// Read health and runner state of enabled inventory hosts, with at most four concurrent SSH sessions.
    /// The host that is this Mac is read locally instead.
    /// Concurrent refresh requests coalesce; failures preserve the last good data.
    pub async fn poll_machines(&self) {
        let Ok(_poll) = self.machine_poll.try_lock() else {
            return;
        };
        self.poll_machines_inner(None).await;
    }

    /// Await the requested observation scope even when automatic polling is in progress.
    pub(crate) async fn poll_machines_wait(&self, machine: Option<&str>) {
        let _poll = self.machine_poll.lock().await;
        self.poll_machines_inner(machine).await;
    }

    async fn poll_machines_inner(&self, machine: Option<&str>) {
        if self.config().demo_mode {
            return;
        }

        // Routes come from this inventory read, so a host edited since the
        // view was built waits for the next poll instead of taking the old route.
        let Ok(inventory) = self.read_inventory().await else {
            return;
        };
        let this_mac = self.resolve_ssh_hosts(&inventory).await.this_mac;
        let view = self.view();
        let mut targets = view
            .machines
            .into_iter()
            .filter(|m| machine.is_none_or(|id| m.id == id || m.preferences_key() == id))
            .filter_map(|m| {
                let stale = matches!(m.tailnet_status, MachineTailnetStatus::Peer { stale: true, .. });
                let offline = m.tailnet.as_ref().is_some_and(|p| !p.online);
                m.desired.map(|d| (d.host, offline, stale))
            })
            // Only a current tailnet read can say a peer is offline. A failed one leaves it read.
            .filter(|(host, offline, stale)| this_mac.contains(&host.id) || !offline || *stale)
            .filter(|(host, ..)| host.enabled)
            .filter(|(host, ..)| inventory.hosts.contains(host))
            .map(|(host, offline, _)| (offline, inventory_machine_key(&host.id), host))
            .collect::<Vec<_>>();
        // Machines last seen offline go last, so their likely timeouts never hold every SSH slot.
        targets.sort_by_key(|(offline, ..)| *offline);
        let mut reads = stream::iter(targets.into_iter().map(|(_, id, target)| {
            let source: Arc<dyn MachineSource> = if this_mac.contains(&target.id) {
                self.this_mac.clone()
            } else {
                self.machine_source.clone()
            };
            async move {
                let inspected = target.clone();
                // A missed deadline leaves the blocking read to end at its own SSH limit.
                let read = async {
                    tokio::task::spawn_blocking(move || source.inspect(&inspected))
                        .await
                        .map_err(|e| format!("The SSH check stopped unexpectedly: {e}"))
                        .and_then(|r| r.map_err(|e| e.to_string()))
                };
                let result = deadline::within("The SSH check", deadline::MACHINE, read).await;
                (id, target, result)
            }
        }))
        .buffer_unordered(4);
        while let Some((id, target, result)) = reads.next().await {
            let now = Utc::now();
            {
                let mut observations = self.obs.write_locked();
                let entry = observations.machines.entry(id).or_insert_with(|| MachineObservation {
                    target: target.clone(),
                    report: Polled::default(),
                });
                if entry.target != target {
                    *entry = MachineObservation {
                        target,
                        report: Polled::default(),
                    };
                }
                entry
                    .report
                    .record(result.map(|r| Timed::new(now, r)).map_err(|e| Timed::new(now, e)));
            }
            self.view_changed();
        }
    }
}
