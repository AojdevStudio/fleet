//! runner-up central pools: one read-only SSH read of the coordinator per poll,
//! or a local read when the coordinator is this Mac.

use std::sync::Arc;

use chrono::Utc;

use super::{Engine, deadline};
use crate::desired::model::{Host, Inventory};
use crate::model::{Polled, PoolsObservation, Timed};
use crate::runner_up::{self, PoolSource};
use crate::sync::RwLockExt;

impl Engine {
    /// Replace the coordinator read with a deterministic boundary in tests.
    pub fn with_pool_source(mut self, source: Arc<dyn PoolSource>) -> Self {
        self.pool_source = source;
        self
    }

    /// Reads runner-up's status, config and tart VMs from the coordinator host the
    /// inventory names. A failed read keeps the last good one beside the error.
    pub async fn poll_pools(&self) {
        if self.config().demo_mode {
            return;
        }
        let Ok(inventory) = self.read_inventory().await else {
            return;
        };
        let Some(runner_up) = inventory.runner_up.clone() else {
            self.obs.write_locked().pools = None;
            return;
        };
        let local_hosts = self.resolve_ssh_hosts(&inventory).await.this_mac;
        let ssh = self.pool_source.clone();
        let local: Arc<dyn PoolSource> = self.this_mac.clone();
        let read = runner_up.clone();
        // A missed deadline leaves the blocking read to end at its own SSH limits.
        let coordinator_read = async {
            tokio::task::spawn_blocking(move || {
                let source = |host: &Host| {
                    if local_hosts.contains(&host.id) {
                        local.clone()
                    } else {
                        ssh.clone()
                    }
                };
                read_coordinator(&inventory, &source)
            })
            .await
            .map_err(|e| format!("The runner-up read stopped unexpectedly: {e}"))
            .and_then(|r| r)
        };
        let result = deadline::within("The runner-up read", deadline::POOLS, coordinator_read).await;
        let now = Utc::now();
        {
            let mut obs = self.obs.write_locked();
            let entry = obs.pools.get_or_insert_with(|| PoolsObservation {
                runner_up: read.clone(),
                report: Polled::default(),
            });
            if entry.runner_up != read {
                *entry = PoolsObservation {
                    runner_up: read,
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

/// The coordinator read, and tart on another Mac when the inventory says so.
/// `source` picks how each host is read: locally for this Mac, else over SSH.
fn read_coordinator(
    inventory: &Inventory,
    source: &dyn Fn(&Host) -> Arc<dyn PoolSource>,
) -> Result<runner_up::PoolsReport, String> {
    let Some(config) = &inventory.runner_up else {
        return Err("The inventory has no [runner_up] section.".into());
    };
    let host = inventory.find_host(&config.host).map_err(|e| e.0)?;
    // A disabled host is never contacted, not even for a read.
    if !host.enabled {
        return Err(format!(
            "The coordinator host {} is disabled in the inventory, so it isn't read.",
            host.id
        ));
    }
    let tart_host = match &config.tart_host {
        Some(id) if id != &config.host => Some(inventory.find_host(id).map_err(|e| e.0)?),
        _ => None,
    };
    let tart_disabled = tart_host.is_some_and(|mac| !mac.enabled);
    let tart_host = tart_host.filter(|mac| mac.enabled);
    let with_tart =
        tart_host.is_none() && !tart_disabled && host.platform == crate::desired::model::Platform::DarwinArm64;
    let output = source(host)
        .read(host, &runner_up::read_script(config, with_tart))
        .map_err(|e| e.to_string())?;
    let tart = match tart_host {
        // A tart read that fails leaves the VM list unknown, not the pools.
        Some(mac) => source(mac).read(mac, &runner_up::tart_script()).ok(),
        None => None,
    };
    runner_up::parse_read(&output, tart.as_deref())
}
