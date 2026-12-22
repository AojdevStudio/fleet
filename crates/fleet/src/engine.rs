//! Engine: owns config, secrets and observations; runs polls; applies user actions.
//!
//! Poll methods never hold a lock across an await and never discard the last
//! good observation on failure — errors are recorded beside it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::Utc;

use crate::derive::derive_without_issues;
use crate::github::{GithubClient, GithubError};
use crate::model::*;
use crate::sync::{MutexExt, RwLockExt};
use crate::{demo, tailscale};

/// How long one read of each source may run before it is recorded as failed, beside its last good
/// read. Each is longer than the limits inside the source (a CLI's 15 seconds, an SSH read's 30, a
/// GitHub request's 20), so their more exact messages win when they fire first. These catch what
/// those limits miss, such as a GitHub scan of many slow pages.
pub mod deadline {
    use std::time::Duration;

    pub const TAILSCALE: Duration = Duration::from_secs(20);
    /// For each machine.
    pub const MACHINE: Duration = Duration::from_secs(45);
    /// The coordinator read and a tart read on another Mac.
    pub const POOLS: Duration = Duration::from_secs(75);
    pub const SLOPALYTICS: Duration = Duration::from_secs(15);
    /// The Fleet broker's board.
    pub const BROKER: Duration = Duration::from_secs(15);
    /// For each GitHub account.
    pub const GITHUB_RUNNERS: Duration = Duration::from_secs(60);
    /// For each GitHub account.
    pub const GITHUB_JOBS: Duration = Duration::from_secs(90);

    /// The error a read records when it misses its deadline.
    pub(crate) fn missed(what: &str, limit: Duration) -> String {
        format!("{what} didn't finish within {} seconds.", limit.as_secs())
    }

    /// `read`, or the error that it missed `limit`.
    pub(crate) async fn within<T>(
        what: &str,
        limit: Duration,
        read: impl Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        tokio::time::timeout(limit, read)
            .await
            .unwrap_or_else(|_| Err(missed(what, limit)))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Github(#[from] GithubError),
    #[error("Couldn't save: {0}")]
    Storage(String),
    /// A change kind that is turned off: see [`desired::change_disabled`].
    #[error("{0}")]
    Disabled(String),
}

pub struct Engine {
    config_path: PathBuf,
    config: RwLock<AppConfig>,
    /// Goes up when a save changes where data comes from: demo data, the inventory or the Fleet
    /// service. Changed only under the config lock.
    settings_revision: AtomicU32,
    obs: RwLock<Observations>,
    secrets: Arc<dyn SecretStore>,
    github: Mutex<HashMap<String, Arc<GithubClient>>>,
    tailscale_status:
        Box<dyn Fn() -> futures::future::BoxFuture<'static, Result<TailnetSnapshot, String>> + Send + Sync>,
    desired: Mutex<desired::DesiredStore>,
    desired_changed: tokio::sync::watch::Sender<u64>,
    desired_io: desired::DesiredIo,
    machine_source: Arc<dyn crate::machine::MachineSource>,
    /// Runs reads and runner scripts for the inventory host that is this Mac.
    this_mac: Arc<dyn crate::this_mac::LocalSource>,
    pool_source: Arc<dyn crate::runner_up::PoolSource>,
    /// Reads the Slopalytics API for the Recording rows.
    http: reqwest::Client,
    /// Reads the Fleet broker: see [`crate::broker::client`].
    broker_http: reqwest::Client,
    /// Reads the broker's token file: see [`crate::broker::TokenReader`].
    broker_tokens: crate::broker::TokenReader,
    /// The broker poll's wake, from a save or a refresh. It keeps one wake while no poll waits.
    broker_wake: tokio::sync::Notify,
    machine_poll: tokio::sync::Mutex<()>,
    /// One job scan at a time, so a slower older scan never replaces a newer one.
    job_poll: tokio::sync::Mutex<()>,
    desired_refresh_gate: tokio::sync::Mutex<()>,
    doctor_gate: tokio::sync::Mutex<()>,
    monitoring: Mutex<crate::monitoring::MonitorStore>,
    /// Findings the user cleared: saved for live data, in memory for demo data.
    clears: Mutex<crate::issues::cleared::ClearStore>,
    demo_clears: Mutex<crate::issues::cleared::ClearStore>,
    /// Lets tests drive Apply, Retire and Decommission. Only test builds can set it.
    disabled_changes_allowed: bool,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("config_path", &self.config_path)
            .finish_non_exhaustive()
    }
}

#[path = "engine_broker.rs"]
mod broker;
pub use broker::BrokerTestSummary;
#[path = "engine_desired.rs"]
pub mod desired;

#[path = "engine_issues.rs"]
mod issues;
#[path = "engine_machines.rs"]
mod machines;
#[path = "engine_monitoring.rs"]
mod monitoring;
#[path = "engine_orgs.rs"]
mod orgs;
#[path = "engine_pools.rs"]
mod pools;
#[path = "engine_secrets.rs"]
mod secrets;
pub use secrets::{MemorySecrets, SecretStore};

impl Engine {
    pub fn load(config_path: impl Into<PathBuf>, secrets: Arc<dyn SecretStore>) -> Result<Self, EngineError> {
        let config_path = config_path.into();
        let config = match std::fs::read_to_string(&config_path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| EngineError::Storage(format!("{}: {e}", config_path.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => AppConfig::default(),
            Err(e) => return Err(EngineError::Storage(e.to_string())),
        };
        let monitoring = crate::monitoring::MonitorStore::load(config_path.with_file_name("monitoring.json"));
        let clears = crate::issues::cleared::ClearStore::load(config_path.with_file_name("cleared-issues.json"));
        let broker = crate::broker::BrokerReads::new(config.broker.clone());
        Ok(Self {
            config_path,
            config: RwLock::new(config),
            settings_revision: AtomicU32::new(0),
            obs: RwLock::new(Observations {
                broker,
                ..Observations::default()
            }),
            secrets,
            github: Mutex::new(HashMap::new()),
            tailscale_status: Box::new(|| Box::pin(tailscale::status())),
            desired: Mutex::new(desired::DesiredStore::default()),
            desired_changed: tokio::sync::watch::channel(0).0,
            desired_io: desired::DesiredIo::default(),
            machine_source: Arc::new(crate::machine::remote_client()),
            this_mac: Arc::new(crate::this_mac::local_client()),
            pool_source: Arc::new(crate::machine::remote_client()),
            http: reqwest::Client::builder()
                .build()
                .map_err(|e| EngineError::Storage(format!("Couldn't start the HTTP client: {e}")))?,
            broker_http: crate::broker::client().map_err(EngineError::Storage)?,
            broker_tokens: crate::broker::TokenReader::default(),
            broker_wake: tokio::sync::Notify::new(),
            machine_poll: tokio::sync::Mutex::new(()),
            job_poll: tokio::sync::Mutex::new(()),
            desired_refresh_gate: tokio::sync::Mutex::new(()),
            doctor_gate: tokio::sync::Mutex::new(()),
            monitoring: Mutex::new(monitoring),
            clears: Mutex::new(clears),
            demo_clears: Mutex::new(crate::issues::cleared::ClearStore::in_memory(demo::cleared_issues())),
            disabled_changes_allowed: false,
        })
    }

    /// Replace the Tailscale source (tests).
    pub fn with_tailscale_source<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<TailnetSnapshot, String>> + Send + 'static,
    {
        self.tailscale_status = Box::new(move || Box::pin(f()));
        self
    }

    /// Notified whenever machine data or desired-state data changes.
    pub fn desired_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.desired_changed.subscribe()
    }

    /// Tells `desired_changes` subscribers the fleet view changed.
    pub(crate) fn view_changed(&self) {
        self.desired_changed.send_modify(|v| *v = v.wrapping_add(1));
    }

    pub fn config(&self) -> AppConfig {
        self.config.read_locked().clone()
    }

    /// The fleet view. Every view also expires clears whose problem changed or went away, so a
    /// recovery the app showed counts even if the problem returns before the next poll.
    /// No disk writes: [`Engine::record_cleared`] saves the removals.
    pub fn view(&self) -> FleetView {
        self.view_of(Board::Built)
    }

    /// [`Engine::view`] without the Fleet broker's board, for the Local API.
    pub(crate) fn api_view(&self) -> FleetView {
        self.view_of(Board::Left)
    }

    /// The settings with their number, read together.
    pub(crate) fn config_and_revision(&self) -> (AppConfig, u32) {
        let config = self.config.read_locked();
        (config.clone(), self.settings_revision.load(Ordering::SeqCst))
    }

    fn view_of(&self, board: Board) -> FleetView {
        let (config, revision) = self.config_and_revision();
        let demo = config.demo_mode;
        let mut clears = self.clear_store(&config).locked();
        let mut view = self.view_with(config, &clears, board);
        view.settings_revision = revision;
        if !demo {
            clears.observe(&view);
        }
        view
    }

    /// The fleet view with `clears` applied. Callers that change the clears hold their lock
    /// across this, so a view never mixes old and new clears.
    fn view_with(&self, config: AppConfig, clears: &crate::issues::cleared::ClearStore, board: Board) -> FleetView {
        let now = Utc::now();
        if config.demo_mode {
            let (demo_config, mut demo_obs) = demo::dataset(now);
            // A Slopalytics URL set while demo data is on is read for real, so its Recording
            // rows can be checked against a test server without touching any machine.
            if config.slopalytics_setting().is_some() {
                demo_obs.slopalytics = self.obs.read_locked().slopalytics.clone();
            }
            let mut view = derive_without_issues(
                &demo_config,
                &demo_obs,
                &crate::demo_desired::plan_inputs(now),
                now,
                DataSource::Demo,
            );
            if board == Board::Built {
                view.broker = (&demo_obs.broker).into();
            }
            crate::issues::attach(&mut view, |i| clears.is_cleared(i));
            return view;
        }
        let plan = self.plan_inputs();
        // Polls read an account's inventory-listed repositories, so the view must count them too.
        let inventory = plan.inventory.as_ref().and_then(|i| i.as_ref().ok());
        let config = orgs::with_inventory_scopes(&config, inventory);
        let obs = self.obs.read_locked();
        let mut view = derive_without_issues(&config, &obs, &plan, now, DataSource::Live);
        if board == Board::Built {
            view.broker = (&obs.broker).into();
        }
        drop(obs);
        self.monitoring
            .locked()
            .attach(&mut view, now, config.desktop_notifications);
        crate::issues::attach(&mut view, |i| clears.is_cleared(i));
        view
    }

    fn update_config(&self, f: impl FnOnce(&mut AppConfig)) -> Result<(), EngineError> {
        let mut config = self.config.write_locked();
        let mut next = config.clone();
        f(&mut next);
        save_json(&self.config_path, &next)?;
        let read_from = |c: &AppConfig| (c.demo_mode, c.inventory_path.clone(), c.broker.clone());
        if read_from(&config) != read_from(&next) {
            // Under the config lock, so no reader pairs these settings with the last number.
            self.settings_revision.fetch_add(1, Ordering::SeqCst);
        }
        *config = next;
        Ok(())
    }

    pub async fn poll_tailscale(&self) {
        let result = deadline::within("The Tailscale read", deadline::TAILSCALE, (self.tailscale_status)()).await;
        if let Err(e) = &result {
            tracing::warn!("tailscale status failed: {e}");
        }
        let now = Utc::now();
        self.obs
            .write_locked()
            .tailscale
            .record(result.map(|s| Timed::new(now, s)).map_err(|e| Timed::new(now, e)));
    }

    /// Reads the Slopalytics API once and records the result for the Recording rows. Without a
    /// URL in the settings or the inventory, it records that as the reason.
    pub async fn poll_slopalytics(&self) {
        let base = self.config().slopalytics_setting().map(str::to_string).or_else(|| {
            self.plan_inputs()
                .inventory
                .and_then(Result::ok)
                .and_then(|inventory| inventory.slopalytics_url)
        });
        let result = match base {
            Some(base) => {
                let read = async {
                    crate::recording::read_pr_evidence(&self.http, &base)
                        .await
                        .map_err(|e| e.to_string())
                };
                deadline::within("The Slopalytics read", deadline::SLOPALYTICS, read).await
            }
            None => Err("No Slopalytics URL is set. Add slopalytics_url to the inventory (docs/FLEET.md).".into()),
        };
        if let Err(e) = &result {
            tracing::warn!("slopalytics read failed: {e}");
        }
        let now = Utc::now();
        self.obs
            .write_locked()
            .slopalytics
            .record(result.map(|e| Timed::new(now, e)).map_err(|e| Timed::new(now, e)));
    }

    /// Live data reads Slopalytics. Demo data reads it only when the user set its URL.
    pub fn reads_slopalytics(&self) -> bool {
        let config = self.config.read_locked();
        !config.demo_mode || config.slopalytics_setting().is_some()
    }

    /// Whether a Tailscale status has been read since launch.
    pub fn tailnet_available(&self) -> bool {
        self.obs.read_locked().tailscale.last_good().is_some()
    }

    pub fn set_local_api(&self, on: bool) -> Result<(), EngineError> {
        self.update_config(|c| c.local_api = on)
    }

    pub fn set_demo_mode(&self, on: bool) -> Result<(), EngineError> {
        self.update_config(|c| c.demo_mode = on)
    }

    /// `None`, or only spaces, falls back to the inventory's `slopalytics_url`. The old server's
    /// numbers are dropped, so they never show under the new one.
    pub fn set_slopalytics_url(&self, url: Option<String>) -> Result<(), EngineError> {
        let url = url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
        self.update_config(|c| c.slopalytics_url = url)?;
        self.obs.write_locked().slopalytics = Polled::default();
        self.view_changed();
        Ok(())
    }

    pub fn set_see_through(&self, level: SeeThrough) -> Result<(), EngineError> {
        self.update_config(|c| c.see_through = level)
    }

    /// Trimmed. `None`, or only spaces, clears it.
    pub fn set_t3_project(&self, project: Option<String>) -> Result<(), EngineError> {
        let project = project.map(|p| p.trim().to_string()).filter(|p| !p.is_empty());
        self.update_config(|c| c.t3_project = project)
    }

    /// The inventory's organization, when the inventory loads.
    pub fn inventory_org(&self) -> Option<String> {
        self.plan_inputs()
            .inventory
            .and_then(Result::ok)
            .map(|inventory| inventory.organization.name)
    }
}

/// Whether a view builds the Fleet broker's board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Board {
    Built,
    Left,
}

fn save_json(path: &Path, value: &impl serde::Serialize) -> Result<(), EngineError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| EngineError::Storage(e.to_string()))?;
    crate::atomic_write::atomic_write(path, &bytes).map_err(|e| EngineError::Storage(e.to_string()))
}
