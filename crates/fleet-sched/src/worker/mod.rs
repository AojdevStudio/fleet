//! `fleet worker`: runs jobs on one machine.
//!
//! The worker registers as one machine, sends an observation every few seconds, takes orders
//! from the service and runs each assigned attempt (see [`attempt`]). An attempt stays in the
//! observation's `live` set from the moment the service accepts its start until no process
//! carries its tag and its class probe finds nothing held.

mod attempt;
#[cfg(target_os = "macos")]
mod marker;
mod readings;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::Method;
use tokio::sync::watch;

use crate::api::{Orders, WorkerSettings};
use crate::core::{AttemptId, MachineId, Observation, Usage};
use crate::http::Api;

pub use readings::TAG;
use readings::{Readings, Tagged};

/// What `fleet worker` needs to start.
#[derive(Debug, Clone)]
pub struct WorkerOptions {
    /// The service.
    pub api: Api,
    /// The machine this worker registers as.
    pub machine: MachineId,
    /// The folder for job folders and the source cache.
    pub data: PathBuf,
}

/// State shared by the worker's tasks.
#[derive(Debug)]
struct Worker {
    api: Api,
    machine: MachineId,
    data: PathBuf,
    settings: WorkerSettings,
    readings: Arc<Mutex<Readings>>,
    /// Attempts this worker runs or drains, with when each started in seconds since the Unix
    /// epoch. Each is listed in `live`.
    live: Mutex<BTreeMap<AttemptId, u64>>,
    /// Held while an observation is built and sent. Adding an attempt to `live` takes it too, so
    /// an observation built before the attempt started never arrives after the start.
    observing: tokio::sync::Mutex<()>,
    /// The stop signal of each attempt this worker runs.
    running: Mutex<BTreeMap<AttemptId, watch::Sender<bool>>>,
    /// Every attempt this worker has taken, so a repeated order does not run it twice.
    seen: Mutex<BTreeSet<AttemptId>>,
    /// Every attempt the service ordered this worker to stop. The service leaves them out of
    /// later orders. A new worker process starts empty, so it hears every stop order again.
    stopping: Mutex<BTreeSet<AttemptId>>,
    /// Serializes changes to the source caches.
    cache: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scan {
    /// Check the marker files of every process.
    Full,
    /// Check the marker files only of processes that started after the oldest live attempt.
    SinceLive,
}

impl Worker {
    /// Finds the processes of every attempt on a blocking thread. A scan that failed is an error,
    /// so nobody takes it for a machine where nothing of an attempt is left.
    async fn scan(&self, scope: Scan) -> Result<BTreeMap<AttemptId, Tagged>, String> {
        let oldest = lock(&self.live).values().min().copied();
        let since = match (scope, oldest) {
            // Start times have whole seconds, so allow for rounding.
            (Scan::SinceLive, Some(oldest)) => oldest.saturating_sub(2),
            (Scan::Full, _) | (Scan::SinceLive, None) => 0,
        };
        let readings = Arc::clone(&self.readings);
        tokio::task::spawn_blocking(move || lock(&readings).scan(since))
            .await
            .map_err(|error| format!("The worker could not look for processes: {error}."))?
    }

    /// Lists `attempt` in `live` without racing an observation in flight.
    async fn hold(&self, attempt: AttemptId) {
        let _observing = self.observing.lock().await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        lock(&self.live).insert(attempt, now);
    }

    fn release(&self, attempt: AttemptId) {
        lock(&self.live).remove(&attempt);
    }
}

/// Runs the worker until the process is stopped.
///
/// # Errors
///
/// Fails when the data folder cannot be created.
pub async fn run(options: WorkerOptions) -> anyhow::Result<()> {
    let settings: WorkerSettings = loop {
        match options.api.get(&format!("/workers/{}/settings", options.machine)).await {
            Ok(settings) => break settings,
            Err(error) if error.is_not_found() || error.is_auth_refused() => anyhow::bail!("{error}"),
            Err(error) => {
                tracing::warn!(%error, "waiting for the service");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    };
    // Git runs in other folders, so every path the worker hands it must be absolute.
    std::fs::create_dir_all(&options.data)?;
    let data = options.data.canonicalize()?;
    let jobs = data.join("jobs");
    let tags = data.join("tags");
    for folder in [&jobs, &tags, &data.join("started")] {
        std::fs::create_dir_all(folder)?;
    }
    let worker = Arc::new(Worker {
        readings: Arc::new(Mutex::new(Readings::new(settings.volumes.clone(), &jobs, &tags)?)),
        api: options.api,
        machine: options.machine,
        data,
        settings,
        live: Mutex::default(),
        observing: tokio::sync::Mutex::default(),
        running: Mutex::default(),
        seen: Mutex::default(),
        stopping: Mutex::default(),
        cache: tokio::sync::Mutex::default(),
    });
    tracing::info!(machine = %worker.machine, server = worker.api.base(), "fleet worker started");
    tokio::spawn(observe_loop(Arc::clone(&worker)));
    orders_loop(worker).await;
    Ok(())
}

/// Sends an observation every `observe_every`. It scans for tagged processes on the first
/// round, and on every round while an attempt is live, so attempts left by an earlier run of
/// the worker keep their reservations until they end.
async fn observe_loop(worker: Arc<Worker>) {
    let mut timer = tokio::time::interval(Duration::from_millis(worker.settings.observe_every.0));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut leftover: BTreeSet<AttemptId> = BTreeSet::new();
    let mut first = true;
    loop {
        timer.tick().await;
        let _observing = worker.observing.lock().await;
        let tracked: BTreeSet<AttemptId> = lock(&worker.live).keys().copied().collect();
        let scanned = if first || !leftover.is_empty() {
            worker.scan(Scan::Full).await
        } else if !tracked.is_empty() {
            worker.scan(Scan::SinceLive).await
        } else {
            Ok(BTreeMap::new())
        };
        let scanned = match scanned {
            Ok(scanned) => scanned,
            // An observation without the attempts it missed would end their reservations.
            Err(error) => {
                tracing::warn!(error, "could not make an observation");
                continue;
            }
        };
        first = false;
        let readings = Arc::clone(&worker.readings);
        let Ok(reading) = tokio::task::spawn_blocking(move || lock(&readings).read()).await else {
            continue;
        };
        leftover = scanned
            .keys()
            .filter(|attempt| !tracked.contains(attempt))
            .copied()
            .collect();
        let fleet_usage = scanned.values().fold(Usage::default(), |sum, tagged| Usage {
            cpu: sum.cpu + tagged.usage.cpu,
            memory: sum.memory + tagged.usage.memory,
        });
        let observation = Observation {
            load_per_core: reading.load_per_core,
            busy: reading.busy,
            memory_total: reading.memory_total,
            memory_available: reading.memory_available,
            swap_used: reading.swap_used,
            pressure: reading.pressure,
            disk_free: reading.disk_free,
            fleet_usage,
            live: tracked.into_iter().chain(scanned.into_keys()).collect(),
        };
        let path = format!("/workers/{}/observe", worker.machine);
        if let Err(error) = worker.api.post_quiet(&path, &observation).await {
            tracing::warn!(%error, "could not send an observation");
        }
    }
}

/// Long-polls for orders and starts or stops attempts.
async fn orders_loop(worker: Arc<Worker>) {
    loop {
        // The newest attempts this worker took or stops. Orders for them are not sent again.
        let newest = |attempts: &BTreeSet<AttemptId>| -> String {
            let newest: Vec<String> = attempts.iter().rev().take(200).map(ToString::to_string).collect();
            newest.join(",")
        };
        let have = newest(&lock(&worker.seen));
        let stopping = newest(&lock(&worker.stopping));
        let wait = Duration::from_secs(20);
        let request = worker
            .api
            .request(Method::GET, &format!("/workers/{}/orders", worker.machine), wait)
            .query(&[
                ("wait_ms", wait.as_millis().to_string()),
                ("have", have),
                ("stopping", stopping),
            ]);
        let orders: Orders = match worker.api.json(request).await {
            Ok(orders) => orders,
            Err(error) => {
                tracing::warn!(%error, "could not fetch orders");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        for attempt in orders.stop {
            if !lock(&worker.stopping).insert(attempt) {
                continue;
            }
            let signal = lock(&worker.running).get(&attempt).cloned();
            match signal {
                Some(signal) => {
                    signal.send_replace(true);
                }
                None => {
                    tokio::spawn(attempt::stop_orphan(Arc::clone(&worker), attempt));
                }
            }
        }
        for order in orders.assign {
            if lock(&worker.seen).insert(order.attempt) {
                tokio::spawn(attempt::run(Arc::clone(&worker), order));
            }
        }
    }
}
