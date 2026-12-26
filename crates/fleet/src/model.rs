//! Data model: persisted config, raw observations, and the derived view the UI renders.
//!
//! Observations are facts with timestamps. The view is a pure function of
//! (config, observations, now) — see `derive.rs`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use crate::machine::{DiskStats, MachineReport, OsFamily};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

// Persisted settings. No secrets: tokens live in the macOS Keychain.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    #[serde(default)]
    pub orgs: Vec<OrgConfig>,
    /// Personal labels, keyed by inventory host or Tailscale node identity.
    #[serde(default)]
    pub machine_preferences: BTreeMap<String, MachinePreferences>,
    /// Send new alert and recovery notifications through the desktop OS.
    #[serde(default)]
    pub desktop_notifications: bool,
    #[serde(default)]
    pub demo_mode: bool,
    /// How much of the desktop shows through the main window.
    #[serde(default)]
    pub see_through: SeeThrough,
    /// Serve the read-only local API on 127.0.0.1 (applies at next launch).
    #[serde(default = "default_true")]
    pub local_api: bool,
    /// The desired-state inventory (`fleet.toml`). Defaults to this
    /// repository's `inventory/fleet.toml`.
    #[serde(default)]
    pub inventory_path: Option<String>,
    /// Slopalytics' base URL for the Recording rows. Overrides the inventory's `slopalytics_url`.
    /// With demo data on, the app reads Slopalytics only when this is set.
    #[serde(default)]
    pub slopalytics_url: Option<String>,
    /// The T3 Code project, as a folder or project ID, for findings with no repository checkout.
    #[serde(default)]
    pub t3_project: Option<String>,
    /// The Fleet broker whose board the app reads. None reads nothing.
    #[serde(default)]
    pub broker: Option<crate::broker::BrokerSetting>,
}

impl AppConfig {
    /// The `slopalyticsUrl` setting, trimmed. Empty counts as unset.
    pub fn slopalytics_setting(&self) -> Option<&str> {
        self.slopalytics_url.as_deref().map(str::trim).filter(|u| !u.is_empty())
    }
}

/// Matches the serde defaults, so a missing settings file and an empty one mean the same.
impl Default for AppConfig {
    fn default() -> Self {
        Self {
            orgs: Vec::new(),
            machine_preferences: BTreeMap::new(),
            desktop_notifications: false,
            demo_mode: false,
            see_through: SeeThrough::default(),
            local_api: true,
            inventory_path: None,
            slopalytics_url: None,
            t3_project: None,
            broker: None,
        }
    }
}

/// A see-through level from 0 (solid) to 100 (the clearest glass). Any integer clamps into that
/// range when read, so a hand-edited settings file or a caller can't hold a level outside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export, type = "number")]
#[serde(from = "i64", into = "u8")]
pub struct SeeThrough(u8);

impl SeeThrough {
    pub fn new(level: i64) -> Self {
        Self(u8::try_from(level.clamp(0, 100)).unwrap_or(100))
    }
}

impl Default for SeeThrough {
    fn default() -> Self {
        Self(50)
    }
}

impl From<i64> for SeeThrough {
    fn from(level: i64) -> Self {
        Self::new(level)
    }
}

impl From<SeeThrough> for u8 {
    fn from(level: SeeThrough) -> Self {
        level.0
    }
}

/// Names and notes kept only in this dashboard's local settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct MachinePreferences {
    pub display_name: Option<String>,
    pub description: Option<String>,
}

/// A count for a view field. Saturates rather than wrapping (it never gets close).
pub(crate) fn count_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn default_true() -> bool {
    true
}

/// A machine's key for an inventory host: `inv:<host id>`.
pub(crate) fn inventory_machine_key(host_id: &str) -> String {
    format!("inv:{host_id}")
}

/// A machine's key for an inventory host matched to its tailnet peer: `ts:<node id>`.
pub(crate) fn tailnet_machine_key(node_id: &str) -> String {
    format!("ts:{node_id}")
}

pub(crate) fn is_tailnet_machine_key(key: &str) -> bool {
    key.starts_with("ts:")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct OrgConfig {
    /// GitHub organization login, e.g. `acme`.
    pub login: String,
    /// API base, `https://api.github.com` unless GitHub Enterprise Server.
    #[serde(default = "default_api_base")]
    pub api_base: String,
    pub repo_scope: RepoScope,
    pub added_at: DateTime<Utc>,
    /// Where the API token comes from.
    #[serde(default)]
    pub auth: OrgAuth,
    /// An organization, or a personal account whose runners are read per repository.
    #[serde(default)]
    pub kind: AccountKind,
}

/// What kind of GitHub account an added login is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub enum AccountKind {
    /// Runners are listed for the whole organization (`admin:org`).
    #[default]
    Organization,
    /// A personal account has no organization runners. Runners and jobs are
    /// listed per repository, with no runner group and no `admin:org` scope.
    User,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub enum OrgAuth {
    /// The GitHub CLI's login (`gh auth token`), held in memory only.
    GhCli,
    /// A token pasted in Settings, stored in this Mac's Keychain.
    #[default]
    Token,
}

pub fn default_api_base() -> String {
    "https://api.github.com".into()
}

/// Which repositories to scan for queued / in-progress jobs. GitHub has no
/// org-wide jobs endpoint, so this bounds API usage.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RepoScope {
    /// The N most recently pushed repos in the org.
    Recent { max_repos: u32 },
    /// Exactly these repos (names without the org prefix).
    Selected { repos: Vec<String> },
    /// Runner status only; never scan jobs.
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Timed<T> {
    pub at: DateTime<Utc>,
    pub value: T,
}

impl<T> Timed<T> {
    pub fn new(at: DateTime<Utc>, value: T) -> Self {
        Self { at, value }
    }
}

/// Every read of one source: the last value it returned, and the error when the latest read failed.
///
/// A failed read keeps the last good value, so "no read yet", "the latest read failed" and
/// "the latest read worked" are three different states. The fields are private so every reader
/// picks one: [`Polled::current`] for a decision that needs data the source still reports,
/// [`Polled::last_good`] for a view that shows old data with its age and the error beside it.
#[derive(Debug, Clone, PartialEq)]
pub struct Polled<T> {
    last_good: Option<Timed<T>>,
    error: Option<Timed<String>>,
}

impl<T> Default for Polled<T> {
    fn default() -> Self {
        Self {
            last_good: None,
            error: None,
        }
    }
}

impl<T> Polled<T> {
    /// A source whose latest read returned `value`.
    pub fn read(value: Timed<T>) -> Self {
        Self {
            last_good: Some(value),
            error: None,
        }
    }

    /// Stores a read: a value clears the error, and an error keeps the last good value.
    pub fn record(&mut self, result: Result<Timed<T>, Timed<String>>) {
        match result {
            Ok(value) => {
                self.last_good = Some(value);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }

    /// The value of the latest read. None before the first read finishes and while reads fail.
    pub fn current(&self) -> Option<&Timed<T>> {
        self.last_good.as_ref().filter(|_| self.error.is_none())
    }

    /// The newest value any read returned, even when a later read failed. Show it with its age
    /// and [`Polled::error`]. Never treat it as what the source reports now.
    pub fn last_good(&self) -> Option<&Timed<T>> {
        self.last_good.as_ref()
    }

    /// Why the latest read failed. None when it worked or no read has finished.
    pub fn error(&self) -> Option<&Timed<String>> {
        self.error.as_ref()
    }

    /// Lets a test edit the stored value in place.
    #[cfg(test)]
    pub(crate) fn last_good_mut(&mut self) -> Option<&mut Timed<T>> {
        self.last_good.as_mut()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Observations {
    pub tailscale: Polled<TailnetSnapshot>,
    /// Keyed by org login (lowercase).
    pub github: BTreeMap<String, OrgObservation>,
    /// Keyed by [`inventory_machine_key`].
    pub machines: BTreeMap<String, MachineObservation>,
    /// The runner-up coordinator, when the inventory names one.
    pub pools: Option<PoolsObservation>,
    /// The Slopalytics PR evidence for the Recording rows.
    pub slopalytics: Polled<crate::recording::PrEvidence>,
    /// The broker setting and its board, kept together.
    pub broker: crate::broker::BrokerReads,
}

/// The runner-up reads for the coordinator the inventory names.
#[derive(Debug, Clone, PartialEq)]
pub struct PoolsObservation {
    pub runner_up: crate::desired::model::RunnerUp,
    report: Polled<crate::runner_up::PoolsReport>,
    /// The good reads before the last one, oldest first.
    earlier: VecDeque<Timed<crate::runner_up::PoolsReport>>,
}

impl PoolsObservation {
    /// A job scan is compared with the two good reads before it began. This many earlier reads
    /// leave those two in place while others land during the scan.
    const EARLIER_READS: usize = 5;

    pub fn new(runner_up: crate::desired::model::RunnerUp) -> Self {
        Self {
            runner_up,
            report: Polled::default(),
            earlier: VecDeque::new(),
        }
    }

    pub fn report(&self) -> &Polled<crate::runner_up::PoolsReport> {
        &self.report
    }

    /// Stores a read. A good read moves the last good one to the earlier reads.
    pub fn record(&mut self, result: Result<Timed<crate::runner_up::PoolsReport>, Timed<String>>) {
        if result.is_ok() {
            self.earlier.extend(self.report.last_good().cloned());
            if self.earlier.len() > Self::EARLIER_READS {
                self.earlier.pop_front();
            }
        }
        self.report.record(result);
    }

    /// The good reads, oldest first.
    fn reads(&self) -> impl DoubleEndedIterator<Item = &Timed<crate::runner_up::PoolsReport>> {
        self.earlier.iter().chain(self.report.last_good())
    }
}

impl Observations {
    /// Stores an account's job scan, and which of its jobs the coordinator reads before it missed.
    pub fn set_jobs(&mut self, org: &str, result: Result<Timed<JobScan>, Timed<String>>) {
        let unlisted = match (&result, &self.pools) {
            (Ok(scan), Some(pools)) => crate::unlisted::unlisted(&scan.value, pools.reads()),
            _ => BTreeSet::new(),
        };
        let good = result.is_ok();
        let entry = self.github.entry(org.to_string()).or_default();
        entry.set_jobs(result);
        if good {
            entry.unlisted = unlisted;
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TailnetSnapshot {
    /// The node this app runs on. It is also in `peers`.
    pub self_node_id: Option<String>,
    /// That node's MagicDNS name and tailnet IPs, lowercase and without a final dot.
    /// Only the identity check uses them. They never match a peer or route a host.
    pub self_names: BTreeSet<String>,
    pub local_online: Option<bool>,
    pub tailnet_name: Option<String>,
    /// Whether Tailscale reports MagicDNS on. False when it doesn't say. A peer can have a
    /// MagicDNS name even when MagicDNS is off, and then OpenSSH can't resolve that name.
    pub magic_dns: bool,
    pub peers: Vec<TailnetPeer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct TailnetPeer {
    pub node_id: String,
    pub hostname: String,
    /// MagicDNS name without the trailing dot.
    pub dns_name: Option<String>,
    /// As reported by Tailscale: `macOS`, `linux`, `windows`, `iOS`, ...
    pub os: String,
    pub ips: Vec<String>,
    pub online: bool,
    pub last_seen: Option<DateTime<Utc>>,
    pub tags: Vec<String>,
    /// SSH host keys the node publishes to the tailnet (Tailscale SSH). Used to
    /// identify peers with Tailscale SSH enabled.
    pub ssh_host_keys: Vec<String>,
}

impl TailnetPeer {
    pub fn address(&self) -> String {
        self.dns_name
            .clone()
            .or_else(|| self.ips.first().cloned())
            .unwrap_or_else(|| self.hostname.clone())
    }
}

#[derive(Debug, Clone, Default)]
pub struct OrgObservation {
    /// Runner polls. Their error also covers runner authentication.
    pub runners: Polled<Vec<GhRunner>>,
    /// Job scans. Their error also covers job authentication, independent of runner polls.
    pub jobs: Polled<JobScan>,
    pub rate_limit: Option<RateLimit>,
    pub missing_token: bool,
    /// The first runner list in the current unbroken run that showed each runner
    /// online and idle with its current labels. Keyed by repository and runner ID,
    /// like GitHub numbers them.
    idle_since: HashMap<(Option<String>, u64), DateTime<Utc>>,
    /// Queued jobs of the last good scan, by ID, that two coordinator reads in a row missed.
    unlisted: BTreeSet<u64>,
}

impl OrgObservation {
    /// Stores a runner poll. A new runner list carries over when each still-idle runner went idle.
    /// A gap long enough to make the last list stale, or a change of labels, starts
    /// a new run, since the runner may have taken and finished a job unseen.
    pub fn set_runners(&mut self, result: Result<Timed<Vec<GhRunner>>, Timed<String>>) {
        let runners = match result {
            Ok(runners) => runners,
            Err(error) => return self.runners.record(Err(error)),
        };
        let previous = self
            .runners
            .last_good()
            .filter(|p| runners.at - p.at <= crate::derive::GITHUB_STALE_AFTER);
        self.idle_since = runners
            .value
            .iter()
            .filter(|r| r.status == "online" && !r.busy)
            .map(|r| {
                let key = idle_key(r);
                let unchanged = previous.is_some_and(|p| {
                    p.value
                        .iter()
                        .any(|old| idle_key(old) == key && crate::labels::same_labels(&old.labels, &r.labels))
                });
                let since = self
                    .idle_since
                    .get(&key)
                    .copied()
                    .filter(|_| unchanged)
                    .unwrap_or(runners.at);
                (key, since)
            })
            .collect();
        self.runners.record(Ok(runners));
    }

    /// Stores a job scan. A runner a new scan saw working loses its idle time, so a
    /// later scan that can't read that work doesn't take the runner for free.
    pub fn set_jobs(&mut self, result: Result<Timed<JobScan>, Timed<String>>) {
        let jobs = match result {
            Ok(jobs) => jobs,
            Err(error) => return self.jobs.record(Err(error)),
        };
        if let Some(runners) = self.runners.last_good() {
            for r in &runners.value {
                if jobs
                    .value
                    .jobs
                    .iter()
                    .any(|j| j.status == "in_progress" && crate::derive::ran_on(r, j))
                {
                    self.idle_since.remove(&idle_key(r));
                }
            }
        }
        self.jobs.record(Ok(jobs));
    }

    /// The last good scan's queued jobs, by ID, that two coordinator reads in a row missed.
    pub fn unlisted(&self) -> &BTreeSet<u64> {
        &self.unlisted
    }

    /// When the runner list first showed this runner idle. None while it is busy or offline,
    /// and after a job scan saw it working until the next runner list.
    pub fn idle_since(&self, runner: &GhRunner) -> Option<DateTime<Utc>> {
        self.idle_since.get(&idle_key(runner)).copied()
    }
}

fn idle_key(r: &GhRunner) -> (Option<String>, u64) {
    (r.repository.as_ref().map(|s| s.to_lowercase()), r.id)
}

#[derive(Debug, Clone, PartialEq)]
pub struct GhRunner {
    pub id: u64,
    pub name: String,
    pub os: String,
    /// `online` / `offline`
    pub status: String,
    pub busy: bool,
    pub labels: Vec<String>,
    pub ephemeral: Option<bool>,
    pub version: Option<String>,
    pub runner_group_id: Option<u64>,
    /// `owner/repo` for a runner read from a repository's runner list. GitHub
    /// numbers repository runners per repository, so two repositories can
    /// each have a runner with the same ID.
    pub repository: Option<String>,
}

/// Why one repository's job scan was skipped or incomplete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export, rename = "FleetJobScanIssue")]
#[serde(rename_all = "camelCase")]
pub struct JobScanIssue {
    /// Repository name (`owner/repo`).
    pub repo: String,
    /// Plain-English reason this repository was not fully scanned.
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobScan {
    /// When the scan began. A queued job may start while the scan runs, so its
    /// wait is counted only up to here.
    pub started_at: DateTime<Utc>,
    pub repos_scanned: Vec<String>,
    /// Repositories skipped automatically because GitHub reports zero Actions workflows in them.
    pub repos_without_workflows: Vec<String>,
    /// True when repositories, runs, or jobs were skipped by a cap or access failure.
    pub truncated: bool,
    /// Repositories that could not be scanned completely, with the exact reason for each.
    pub issues: Vec<JobScanIssue>,
    pub jobs: Vec<GhJob>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GhJob {
    pub id: u64,
    pub run_id: u64,
    /// `owner/name`
    pub repo: String,
    pub name: String,
    pub workflow_name: Option<String>,
    /// `queued`, `in_progress`, `waiting`, `pending`, `requested`, `completed`
    pub status: String,
    pub labels: Vec<String>,
    pub runner_id: Option<u64>,
    pub runner_name: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub html_url: Option<String>,
    pub head_branch: Option<String>,
    pub pull_request: JobPullRequest,
}

/// The GitHub label that runner-up's `label:fleet-priority` order rule ranks ahead of other repositories' jobs.
pub const PRIORITY_LABEL: &str = "fleet-priority";

/// The open pull request a job's run belongs to, found by the run's linked pull requests or its branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum JobPullRequest {
    /// No open pull request in the job's repository has the run or its branch.
    None,
    /// An open pull request. `prioritized` is true when it carries [`PRIORITY_LABEL`].
    Open {
        #[ts(type = "number")]
        number: u64,
        prioritized: bool,
    },
    /// The repository's open pull requests couldn't be read, so this isn't known.
    Unknown { reason: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct RateLimit {
    pub limit: u32,
    pub remaining: u32,
    pub resets_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct MachineObservation {
    /// Exact collection configuration, so edited hosts never inherit old facts.
    pub target: crate::desired::model::Host,
    pub report: Polled<MachineReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub enum DataSource {
    Live,
    Demo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetView {
    pub generated_at: DateTime<Utc>,
    /// Goes up when a saved setting changes where data comes from: demo data, the inventory or the
    /// Fleet service. A page that reads on its own, such as Projects, shows
    /// only an answer that carries this number.
    #[serde(default)]
    pub settings_revision: u32,
    pub source: DataSource,
    pub summary: FleetSummary,
    /// Shared attention findings; summary.attention counts the ones that aren't cleared.
    pub issues: Vec<crate::issues::FleetIssue>,
    /// The inventory's hosts. Nothing outside the inventory is a machine.
    pub machines: Vec<MachineView>,
    /// GitHub runners not tied to any machine or pool place.
    pub unmatched_runners: Vec<RunnerView>,
    /// GitHub runners in a runner-up place, each with its `place`.
    #[serde(default)]
    pub pool_runners: Vec<RunnerView>,
    /// Tailnet devices no inventory host names, offered by Add machine. Never contacted.
    #[serde(default)]
    pub tailnet_devices: Vec<crate::add_machine::TailnetDeviceView>,
    pub queue: QueueView,
    /// Desired state from `inventory/fleet.toml`: errors, last check, the current change.
    pub plan: crate::fleet_plan::FleetPlanStatus,
    pub orgs: Vec<OrgStatusView>,
    pub tailnet: TailnetStatusView,
    pub monitoring: crate::monitoring::FleetMonitoring,
    /// runner-up central pools, when the inventory names a coordinator.
    #[serde(default)]
    pub pools: Option<crate::runner_up::PoolsView>,
    /// Repositories moving to the central pools, from the inventory's `[[rollout]]` list.
    #[serde(default)]
    pub rollout: Vec<crate::rollout::RolloutRepoView>,
    /// The Fleet broker's board, for the app only. The Local API has no credential of its own, so
    /// no read route and no schema entry carries it.
    #[serde(default)]
    #[schemars(skip)]
    pub broker: crate::broker::view::BrokerView,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetSummary {
    pub machines: u32,
    pub machines_connected: u32,
    pub runners: u32,
    pub runners_online: u32,
    pub runners_busy: u32,
    pub runners_offline: u32,
    pub runners_unknown: u32,
    pub queued_jobs: u32,
    pub attention: u32,
    /// Hosts per kind. The counts add up to `machines`.
    #[serde(default)]
    pub hosts_by_kind: HostKindCounts,
}

/// How many hosts of each kind the fleet has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export, rename = "FleetHostKindCounts")]
#[serde(rename_all = "camelCase")]
pub struct HostKindCounts {
    pub machine: u32,
    pub node: u32,
    pub vps: u32,
    pub storage: u32,
    pub runner: u32,
}

impl HostKindCounts {
    pub fn add(&mut self, kind: crate::desired::model::HostKind) {
        use crate::desired::model::HostKind;
        let count = match kind {
            HostKind::Machine => &mut self.machine,
            HostKind::Node => &mut self.node,
            HostKind::Vps => &mut self.vps,
            HostKind::Storage => &mut self.storage,
            HostKind::Runner => &mut self.runner,
        };
        *count += 1;
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct MachineView {
    /// Stable selection key: `ts:<tailscale node id>`, `inv:<inventory host>`
    pub id: String,
    pub display_name: String,
    pub description: Option<String>,
    pub host: String,
    pub os: Option<OsFamily>,
    pub os_version: Option<String>,
    pub tailnet: Option<TailnetPeer>,
    pub tailnet_status: MachineTailnetStatus,
    /// The Mac this app runs on. It is read locally, never over SSH.
    pub this_mac: bool,
    pub connection: MachineConnection,
    pub health: Option<HealthView>,
    pub diagnostics: Option<crate::machine_diagnostics::MachineDiagnostics>,
    /// Cirro on the machine and its PR evidence from Slopalytics.
    pub recording: crate::recording::RecordingView,
    pub monitoring: crate::monitoring::FleetMachineMonitoring,
    pub runners: Vec<RunnerView>,
    pub warnings: Vec<String>,
    /// What the inventory declares for this machine, if it's a fleet host.
    pub desired: Option<crate::fleet_plan::MachineDesired>,
    /// What role the host plays in the fleet.
    #[serde(default)]
    pub kind: crate::desired::model::HostKind,
}

impl MachineView {
    /// Inventory identity survives periods when the tailnet peer is unavailable.
    pub(crate) fn preferences_key(&self) -> String {
        self.desired
            .as_ref()
            .map_or_else(|| self.id.clone(), |d| inventory_machine_key(&d.host.id))
    }
}

/// Which tailnet node a machine is, for its Tailnet status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MachineTailnetStatus {
    /// The remote peer in `MachineView::tailnet`. `ssh_over_tailnet` is false when SSH reaches it
    /// by another name, such as a LAN address. `stale` is true when the latest tailnet read failed
    /// and the peer comes from cached data.
    Peer {
        ssh_over_tailnet: bool,
        stale: bool,
    },
    /// The node this app runs on. `online` is from the current tailnet read.
    ThisMac {
        online: Option<bool>,
    },
    /// The machine's last complete read found no Tailscale CLI, so SSH reaches it another way.
    NotInstalled,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MachineConnection {
    /// A recent successful read over SSH.
    Connected {
        checked_at: DateTime<Utc>,
    },
    /// An older read retained after a failure or missed poll.
    Stale {
        checked_at: DateTime<Utc>,
        reason: String,
    },
    Offline {
        last_seen: Option<DateTime<Utc>>,
    },
    Error {
        detail: String,
    },
    /// Disabled in the inventory; no automatic SSH checks.
    Disabled,
    /// No attempt has completed yet.
    Pending,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct HealthView {
    pub as_of: DateTime<Utc>,
    /// True when `as_of` is old: render greyed with "as of", never as zero.
    pub stale: bool,
    pub cpu_percent: Option<f32>,
    pub load_average: Option<[f64; 3]>,
    pub logical_cores: Option<u32>,
    #[ts(type = "number | null")]
    pub memory_total_bytes: Option<u64>,
    #[ts(type = "number | null")]
    pub memory_available_bytes: Option<u64>,
    pub disks: Vec<DiskStats>,
    #[ts(type = "number | null")]
    pub uptime_secs: Option<u64>,
    /// Native boot-session identity; changing uptime alone does not prove a reboot.
    pub boot_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub enum Tri {
    Yes,
    No,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RunnerActivity {
    /// GitHub reports it running a job.
    Busy {
        since: Option<DateTime<Utc>>,
    },
    /// GitHub reports it online and idle.
    Idle,
    Offline,
    /// No fresh source: show last known facts as stale.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct RunnerView {
    /// Stable selection key: `gh:<org>:<id>` for an organization's runner,
    /// `gh:<owner>/<repo>:<id>` for a repository's runner, or
    /// `inv:<host>:<runner>` for an inventory runner GitHub doesn't list.
    pub key: String,
    pub name: String,
    pub org: Option<String>,
    pub machine_id: Option<String>,
    /// The runner-up place this pool runner runs in.
    pub place: Option<String>,
    pub installed: Tri,
    pub connected: Tri,
    pub activity: RunnerActivity,
    pub github: Option<GithubRunnerFacts>,
    pub local: Option<LocalRunnerFacts>,
    /// Only set when the GitHub jobs API actually links a job to this runner.
    pub current_job: Option<JobView>,
    pub warnings: Vec<String>,
    /// What the inventory says about this runner, if its machine is a fleet host.
    pub desired: Option<crate::fleet_plan::RunnerDesired>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct GithubRunnerFacts {
    #[ts(type = "number")]
    pub id: u64,
    pub status: String,
    pub busy: bool,
    pub labels: Vec<String>,
    pub os: String,
    pub version: Option<String>,
    pub ephemeral: Option<bool>,
    pub as_of: DateTime<Utc>,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct LocalRunnerFacts {
    pub install_dir: String,
    pub configured: bool,
    pub service_state: String,
    pub version: Option<String>,
    pub as_of: DateTime<Utc>,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    #[ts(type = "number")]
    pub id: u64,
    pub name: String,
    pub workflow_name: Option<String>,
    pub repo: String,
    pub branch: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub html_url: Option<String>,
    pub labels: Vec<String>,
    pub pull_request: JobPullRequest,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct QueueView {
    pub jobs: Vec<QueuedJobView>,
    /// Queued jobs that match no observed runner by label and don't ask for
    /// `self-hosted` (typically GitHub-hosted `ubuntu-latest`). Counted, not listed.
    pub other_queued: u32,
    /// False when job data is missing or stale for some org.
    pub complete: bool,
    pub as_of: Option<DateTime<Utc>>,
    /// How long a job may wait while a matching runner is idle before it counts as stuck.
    pub stuck_after_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct QueuedJobView {
    pub org: String,
    pub job: JobView,
    pub created_at: Option<DateTime<Utc>>,
    /// Runners that match the job: every job label is on the runner, and a
    /// repository runner belongs to the job's repository. Runner-group access
    /// isn't checked.
    pub compatible_runners: Vec<String>,
    pub compatible_online: u32,
    pub compatible_idle: u32,
    /// The runner-up pool the job waits for. Its one-job runners start for a job, so none matches
    /// it beforehand.
    #[serde(default)]
    pub pool: Option<String>,
    /// False until GitHub returns a current runner list for the organization
    /// (including after a failed runner poll). While false, the job is never
    /// marked stuck and `compatibleOnline` and `compatibleIdle` are 0, though
    /// `compatibleRunners` may still reflect the last cached runner list.
    pub runners_known: bool,
    /// Why the job isn't moving. None while it waits normally for a runner.
    pub stuck: Option<QueueStuck>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct QueueStuck {
    pub reason: QueueStuckReason,
    /// The reason as a sentence for people.
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub enum QueueStuckReason {
    /// Runners have the job's labels, but each is registered to another repository.
    OtherRepository,
    /// No observed runner has every label the job asks for.
    NoLabelMatch,
    /// Every matching runner is offline or has no fresh data.
    RunnersOffline,
    /// A matching runner was already idle when the last job scan began, and the job
    /// had waited past the limit by then.
    WaitedPastLimit,
    /// GitHub has held the pool job past [`crate::unlisted::UNLISTED_AFTER`], and the runner-up
    /// coordinator doesn't list it.
    Unlisted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct OrgStatusView {
    pub login: String,
    pub has_token: bool,
    pub runners_as_of: Option<DateTime<Utc>>,
    pub jobs_as_of: Option<DateTime<Utc>>,
    pub repos_scanned: u32,
    #[serde(default)]
    pub repos_skipped_no_workflows: Vec<String>,
    pub jobs_truncated: bool,
    #[serde(default)]
    pub job_scan_issues: Vec<JobScanIssue>,
    /// Both reads' errors, for the account's status.
    pub error: Option<String>,
    /// The latest runner read's error, beside `runners_as_of`.
    #[serde(default)]
    pub runners_error: Option<String>,
    /// The latest job scan's error, beside `jobs_as_of`.
    #[serde(default)]
    pub jobs_error: Option<String>,
    pub rate_limit: Option<RateLimit>,
    pub repo_scope: RepoScope,
    pub auth: OrgAuth,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct TailnetStatusView {
    pub local_online: Option<bool>,
    pub available: bool,
    pub tailnet_name: Option<String>,
    pub as_of: Option<DateTime<Utc>>,
    pub error: Option<String>,
    /// Whether Tailscale reports MagicDNS on. Add machine offers entries only then.
    #[serde(default)]
    pub magic_dns: bool,
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_settings_file_from_before_see_through_loads_the_picked_look() {
        let config: AppConfig = serde_json::from_str(r#"{"demoMode": true}"#).expect("old settings parse");
        assert_eq!(u8::from(config.see_through), 50);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(300))]

        #[test]
        fn see_through_reads_any_integer_into_0_to_100_keeping_order(a in any::<i64>(), b in any::<i64>()) {
            let level: SeeThrough = serde_json::from_str(&a.to_string()).expect("any integer parses");
            let stored = u8::from(level);
            prop_assert!(stored <= 100);
            if (0..=100).contains(&a) {
                prop_assert_eq!(i64::from(stored), a);
            }
            prop_assert!(a > b || SeeThrough::new(a) <= SeeThrough::new(b));
            let json = serde_json::to_string(&level).expect("a level serializes");
            prop_assert_eq!(serde_json::from_str::<SeeThrough>(&json).expect("round trip"), level);
        }
    }
}
