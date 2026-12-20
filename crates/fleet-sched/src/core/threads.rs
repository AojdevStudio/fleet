//! T3 delegates reserve concurrent thread slots, separately from processes run by workers.
use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};

use serde::{Deserialize, Serialize};

use super::ids::Fence;

/// Default lifetime of an unconfirmed hold before it expires (30 minutes).
pub const DEFAULT_HOLD_TTL_MS: u64 = 30 * 60 * 1000;
/// Maximum allowed configured hold lifetime (7 days).
pub const MAX_HOLD_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// Default maximum allowed positive clock skew (stored high-water mark minus wall clock)
/// before warning and refusing new grants (60 seconds).
pub const DEFAULT_MAX_CLOCK_SKEW_MS: u64 = 60 * 1000;
/// Maximum allowed configured clock-skew threshold (7 days).
pub const MAX_MAX_CLOCK_SKEW_MS: u64 = MAX_HOLD_TTL_MS;

const DEFAULT_HOLD_TTL: NonZeroU64 = match NonZeroU64::new(DEFAULT_HOLD_TTL_MS) {
    Some(value) => value,
    None => unreachable!(),
};

const DEFAULT_MAX_CLOCK_SKEW: NonZeroU64 = match NonZeroU64::new(DEFAULT_MAX_CLOCK_SKEW_MS) {
    Some(value) => value,
    None => unreachable!(),
};

fn default_hold_ttl_ms() -> NonZeroU64 {
    DEFAULT_HOLD_TTL
}

fn default_max_clock_skew_ms() -> NonZeroU64 {
    DEFAULT_MAX_CLOCK_SKEW
}

/// Returns the provider prefix of a `provider/model` string, or the whole string when it has no `/`.
pub fn provider_of(model: &str) -> &str {
    model.split_once('/').map_or(model, |(provider, _)| provider)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadPolicy {
    pub cores_per_thread: NonZeroU32,
    pub mb_per_thread: NonZeroU32,
    #[serde(default = "default_hold_ttl_ms")]
    pub hold_ttl_ms: NonZeroU64,
    #[serde(default = "default_max_clock_skew_ms")]
    pub max_clock_skew_ms: NonZeroU64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, u32>,
    pub hosts: BTreeMap<String, Host>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub limit: u32,
    pub environments: BTreeMap<String, Environment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    pub limit: u32,
    pub protect_cores: u32,
    pub protect_mb: u32,
    pub projects: BTreeSet<String>,
}

/// A successful, complete read by the trusted T3 caller. Omit failed reads entirely.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub at_ms: u64,
    pub active: u32,
    pub cpu_count: u32,
    pub cpu_used_percent: u32,
    pub available_mb: u32,
    pub healthy: bool,
    pub projects: BTreeMap<String, String>,
    pub models: BTreeSet<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Reserve {
        key: String,
        project: String,
        model: String,
        samples: BTreeMap<String, Sample>,
        /// The caller's own environment. With it the key never waits. When Fleet would pick
        /// this environment, or none, it leaves the work to the caller and ends the key. Only an
        /// absent field means none. An explicit `null` is refused like any other malformed name.
        #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
        local: Option<String>,
        /// Explicit opt-in for callers that decode the `expired` reply state.
        /// Callers that omit this field (or pass `false`) receive `withdrawn` for an expired hold.
        #[serde(default, deserialize_with = "present_bool", skip_serializing_if = "Option::is_none")]
        allow_expired: Option<bool>,
    },
    Finish {
        key: String,
        child: String,
        /// Optional hold fence returned by `launch`. When supplied, it must match the hold's fence.
        #[serde(default, deserialize_with = "present_fence", skip_serializing_if = "Option::is_none")]
        fence: Option<Fence>,
    },
    /// The trusted caller has proof the launch was never sent or was refused before creation.
    NotStarted {
        key: String,
        environment: String,
        /// Optional hold fence returned by `launch`. When supplied, it must match the hold's fence.
        #[serde(default, deserialize_with = "present_fence", skip_serializing_if = "Option::is_none")]
        fence: Option<Fence>,
    },
    Status {
        key: String,
        /// Explicit opt-in for callers that decode the `expired` reply state.
        /// Callers that omit this field (or pass `false`) receive `withdrawn` for an expired hold.
        #[serde(default, deserialize_with = "present_bool", skip_serializing_if = "Option::is_none")]
        allow_expired: Option<bool>,
    },
}

/// Reads a field that is there as a string. `#[serde(default)]` covers the absent field.
fn present<'de, D: serde::Deserializer<'de>>(field: D) -> Result<Option<String>, D::Error> {
    String::deserialize(field).map(Some)
}

/// Reads a present boolean field, refusing explicit `null`.
fn present_bool<'de, D: serde::Deserializer<'de>>(field: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(field).map(Some)
}

/// Reads a present `fence` field as a [`Fence`], refusing explicit `null`.
fn present_fence<'de, D: serde::Deserializer<'de>>(field: D) -> Result<Option<Fence>, D::Error> {
    Fence::deserialize(field).map(Some)
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub environment_id: String,
    pub project_id: String,
    pub provider_instance_id: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Disabled,
    Restricted,
    Missing,
    Stale,
    Pressure,
    NoProject,
    NoModel,
    ProviderLimit,
    HostFull,
    Busy,
    Cpu,
    Memory,
    Free(u32),
}

#[derive(Debug, Serialize)]
pub struct Decision {
    pub target: Option<Target>,
    pub verdicts: BTreeMap<String, Verdict>,
}

#[derive(Debug)]
pub struct Inputs<'a> {
    pub project: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub samples: &'a BTreeMap<String, Sample>,
    pub held: &'a BTreeMap<String, u32>,
    pub provider_held: &'a BTreeMap<String, u32>,
    pub now: u64,
    pub stale_ms: u64,
}

/// Active slot holds, counted both per environment and fleet-wide per provider.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Holds {
    pub environments: BTreeMap<String, u32>,
    pub providers: BTreeMap<String, u32>,
}

impl Holds {
    pub(crate) fn add(&mut self, environment: String, model: &str) {
        let env_count = self.environments.entry(environment).or_default();
        *env_count = env_count.saturating_add(1);
        let provider_count = self.providers.entry(provider_of(model).to_owned()).or_default();
        *provider_count = provider_count.saturating_add(1);
    }

    /// Counts `record` against capacity iff it is a live hold at `now`.
    pub(crate) fn record_at(&mut self, record: &Record, now: u64) {
        if let StoredState::Held { environment, .. } = record.state_at(now) {
            self.add(environment.to_owned(), &record.model);
        }
    }
}

impl ThreadPolicy {
    pub fn unique_environments(&self) -> bool {
        let mut seen = BTreeSet::new();
        self.hosts.keys().all(|name| !name.trim().is_empty())
            && self.hosts.values().flat_map(|h| h.environments.iter()).all(|(id, e)| {
                !id.trim().is_empty() && seen.insert(id) && e.projects.iter().all(|p| !p.trim().is_empty())
            })
    }

    pub fn valid_providers(&self) -> bool {
        self.providers.keys().all(|name| {
            let trimmed = name.trim();
            !trimmed.is_empty() && trimmed == name && !name.contains('/')
        })
    }

    pub fn valid_hold_ttl(&self) -> bool {
        self.hold_ttl_ms.get() <= MAX_HOLD_TTL_MS
    }

    pub fn valid_max_clock_skew(&self) -> bool {
        self.max_clock_skew_ms.get() <= MAX_MAX_CLOCK_SKEW_MS
    }

    /// Whether positive clock skew (`high_water_ms - wall_now_ms`) exceeds the configured bound.
    pub fn clock_skew_exceeded(&self, clock_skew_ms: u64) -> bool {
        clock_skew_ms > self.max_clock_skew_ms.get()
    }

    /// Count live T3 activity conservatively. A launch visible in both sources can cost two slots
    /// until completion. Unconfirmed holds expire after `hold_ttl_ms` so lost replies reclaim capacity.
    pub fn decide(&self, input: &Inputs<'_>) -> Decision {
        let mut verdicts = BTreeMap::new();
        let mut best = 0;
        let mut target = None;
        let provider_free = self
            .providers
            .get(input.provider)
            .map(|&limit| limit.saturating_sub(input.provider_held.get(input.provider).copied().unwrap_or_default()));
        for host in self.hosts.values() {
            let host_free = host.environments.keys().fold(host.limit, |free, id| {
                free.saturating_sub(input.held.get(id).copied().unwrap_or_default())
            });
            for (id, env) in &host.environments {
                let verdict = self.admit(input, id, env, host_free, provider_free);
                if let Verdict::Free(slots) = verdict
                    && slots > best
                {
                    best = slots;
                    target = Some(Target {
                        environment_id: id.clone(),
                        project_id: input.samples[id].projects[input.project].clone(),
                        provider_instance_id: input.provider.to_owned(),
                        model: input.model.to_owned(),
                    });
                }
                verdicts.insert(id.clone(), verdict);
            }
        }
        Decision { target, verdicts }
    }

    fn admit(&self, i: &Inputs<'_>, id: &str, e: &Environment, host_free: u32, provider_free: Option<u32>) -> Verdict {
        if e.limit == 0 {
            return Verdict::Disabled;
        }
        if !e.projects.contains(i.project) {
            return Verdict::Restricted;
        }
        let Some(s) = i.samples.get(id) else {
            return Verdict::Missing;
        };
        if s.at_ms > i.now || i.now - s.at_ms >= i.stale_ms {
            return Verdict::Stale;
        }
        if !s.healthy || s.cpu_used_percent > 100 {
            return Verdict::Pressure;
        }
        if s.projects.get(i.project).is_none_or(|p| p.trim().is_empty()) {
            return Verdict::NoProject;
        }
        if !s.models.contains(&format!("{}/{}", i.provider, i.model)) {
            return Verdict::NoModel;
        }
        if provider_free == Some(0) {
            return Verdict::ProviderLimit;
        }
        if host_free == 0 {
            return Verdict::HostFull;
        }
        let held = i.held.get(id).copied().unwrap_or_default();
        let room = e.limit.saturating_sub(s.active).saturating_sub(held);
        if room == 0 {
            return Verdict::Busy;
        }
        let idle = u64::from(s.cpu_count) * u64::from(100 - s.cpu_used_percent) / 100;
        let cpu = (u32::try_from(idle).unwrap_or_default().saturating_sub(e.protect_cores) / self.cores_per_thread)
            .saturating_sub(held);
        if cpu == 0 {
            return Verdict::Cpu;
        }
        let mem = (s.available_mb.saturating_sub(e.protect_mb) / self.mb_per_thread).saturating_sub(held);
        if mem == 0 {
            return Verdict::Memory;
        }
        Verdict::Free(room.min(host_free).min(cpu).min(mem))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    pub project: String,
    pub model: String,
    pub environment: Option<String>,
    pub child: Option<String>,
    pub withdrawn: bool,
    /// The caller's own environment, when Fleet left the request to it. Such a key holds nothing.
    pub ran_locally: Option<String>,
    /// Unix milliseconds when the hold was granted. `None` for non-granted rows or unmigrated holds.
    pub granted_ms: Option<u64>,
    /// Unix milliseconds deadline fixed at grant (`granted_ms + hold_ttl_ms` at grant time).
    /// Changing `hold_ttl_ms` later never alters an existing hold's deadline.
    pub expires_at_ms: Option<u64>,
    /// Deadline derived from a pre-deadline intermediate (`ebd5116`) row's own recorded
    /// `evidence.policy.hold_ttl_ms`, populated only when `granted_ms` is present and
    /// `expires_at_ms` is absent in SQLite. Never derived from the current policy setting.
    pub intermediate_expires_at_ms: Option<u64>,
    /// Monotonic fence minted when the hold was granted. `None` for non-granted rows or unmigrated holds.
    pub fence: Option<Fence>,
    /// Unix milliseconds when a write transaction durably expired this hold.
    /// Once `Some(_)`, the hold is expired forever regardless of clock or policy changes.
    pub expired_ms: Option<u64>,
}

/// Capacity limits parsed from an intermediate hold's own `evidence.policy`, used to detect
/// whether capacity could already have been reclaimed before migration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RecordedPolicyLimits {
    pub env_limits: BTreeMap<String, u32>,
    /// Host name -> (host limit, environments belonging to that host).
    pub host_limits: BTreeMap<String, (u32, BTreeSet<String>)>,
    pub provider_limits: BTreeMap<String, u32>,
}

/// Live-candidate hold inspected before serving an intermediate (`ebd5116`) store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntermediateCandidate {
    pub key: String,
    pub environment: String,
    pub model: String,
    pub granted_ms: Option<u64>,
    pub expires_at_ms: Option<u64>,
    pub fence: Option<Fence>,
    /// Present iff this row is intermediate (`granted_ms.is_some() && expires_at_ms.is_none()`):
    /// `Ok(ttl)` from `evidence.policy.hold_ttl_ms`, or `Err(reason)` when evidence is unusable.
    pub evidence_ttl: Option<Result<NonZeroU64, String>>,
    /// `evidence.held` map recorded at grant time, when parseable.
    pub recorded_held: Option<BTreeMap<String, u32>>,
    /// Policy limits recorded in `evidence.policy` at grant time, when parseable.
    pub recorded_limits: Option<RecordedPolicyLimits>,
}

impl IntermediateCandidate {
    pub(crate) fn is_intermediate(&self) -> bool {
        self.granted_ms.is_some() && self.expires_at_ms.is_none()
    }

    pub(crate) fn resolved_deadline(&self) -> Option<u64> {
        self.expires_at_ms.or_else(|| {
            let granted = self.granted_ms?;
            let ttl = self.evidence_ttl.as_ref()?.as_ref().ok()?;
            Some(granted.saturating_add(ttl.get()))
        })
    }
}

/// Result of auditing live-candidate holds on a store that may contain unmigrated intermediate rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct IntermediateAudit {
    /// Intermediate keys lacking a usable `evidence.policy.hold_ttl_ms`.
    pub missing_evidence: BTreeMap<String, String>,
    /// Keys whose live/expired status is ambiguous because capacity limits, prior reclamation
    /// evidence, or a clock rollback prevent proving them live or expired.
    pub ambiguous_keys: BTreeSet<String>,
    /// Human-readable conflict descriptions.
    pub reasons: Vec<String>,
}

impl IntermediateAudit {
    pub(crate) fn has_conflicts(&self) -> bool {
        !self.missing_evidence.is_empty() || !self.ambiguous_keys.is_empty()
    }

    pub(crate) fn affected_keys(&self) -> BTreeSet<String> {
        self.missing_evidence
            .keys()
            .cloned()
            .chain(self.ambiguous_keys.iter().cloned())
            .collect()
    }

    pub(crate) fn format_error(&self) -> String {
        let keys: Vec<String> = self.affected_keys().into_iter().collect();
        let details = self.reasons.join(" ");
        format!(
            "Thread store requires offline reconciliation before serving. Affected keys: [{}]. {details} Stop fleet serve and run `fleet thread-store reconcile --config <service.toml>` to inspect and resolve these holds.",
            keys.join(", ")
        )
    }
}

/// Metadata minted by the core when a reserve grants a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HoldGrant {
    pub granted_ms: u64,
    pub expires_at_ms: u64,
    pub fence: Fence,
}

/// Where a stored key stands. Read-only views (`board` and `status`) classify records through
/// [`Record::durable_state`] so reads never observe a revived hold; write transactions classify
/// records through [`Record::state_at`] and persist `expired_ms` before reclaiming capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoredState<'a> {
    Waiting,
    Held {
        environment: &'a str,
        fence: Option<Fence>,
    },
    /// A hold with no child whose lifetime elapsed. It holds no capacity and is never revived.
    Expired {
        environment: &'a str,
        fence: Option<Fence>,
    },
    Finished {
        environment: &'a str,
        child: &'a str,
    },
    Withdrawn,
    /// Fleet left the request to the caller's own machine and holds nothing for it. Fleet does
    /// not know whether a child started there. The key is terminal.
    RanLocally {
        environment: &'a str,
    },
}

impl Record {
    /// Classifies this record from durable database state alone (never wall clock or policy TTL).
    ///
    /// A hold that no write transaction has expired yet has not had its capacity reclaimed, so
    /// showing it as `Held` is accurate and prevents read paths from ever observing a revived hold.
    pub(crate) fn durable_state(&self) -> StoredState<'_> {
        if self.withdrawn {
            return StoredState::Withdrawn;
        }
        if let Some(environment) = self.ran_locally.as_deref() {
            return StoredState::RanLocally { environment };
        }
        match (self.environment.as_deref(), self.child.as_deref()) {
            (Some(environment), Some(child)) => StoredState::Finished { environment, child },
            (Some(environment), None) => {
                if self.expired_ms.is_some() {
                    StoredState::Expired {
                        environment,
                        fence: self.fence,
                    }
                } else {
                    StoredState::Held {
                        environment,
                        fence: self.fence,
                    }
                }
            }
            (None, Some(_) | None) => StoredState::Waiting,
        }
    }

    /// Classifies this record for read-only views (`board` and `status`).
    ///
    /// Current-shape (`expires_at_ms = Some(_)`) and pre-lease (`granted_ms = None`) holds classify
    /// solely from durable `expired_ms`, so a hold whose capacity has not been reclaimed stays
    /// `Held` and can never appear revived. Unmigrated intermediate (`ebd5116`) holds carry their
    /// original evidence deadline in `intermediate_expires_at_ms` and classify as `Expired` once
    /// `now` has reached it, because `ebd5116` reclaimed capacity without stamping `expired_ms`.
    pub(crate) fn read_state_at(&self, now: u64) -> StoredState<'_> {
        match self.durable_state() {
            StoredState::Held { environment, fence }
                if self.intermediate_expires_at_ms.is_some_and(|deadline| now >= deadline) =>
            {
                StoredState::Expired { environment, fence }
            }
            other => other,
        }
    }

    /// Fixed deadline for this hold, either stored in `expires_at_ms` or derived from an
    /// intermediate row's own recorded `evidence.policy.hold_ttl_ms`. Pre-lease rows with neither
    /// return `None` so they are never expired before migration. Never uses the current policy TTL.
    pub(crate) fn deadline(&self) -> Option<u64> {
        self.expires_at_ms.or(self.intermediate_expires_at_ms)
    }

    /// Classifies this stored record at `now` (Unix ms) inside a transaction.
    ///
    /// A hold with durable `expired_ms` is always `Expired`. Otherwise a hold whose fixed deadline
    /// has been reached (`now >= deadline`) is `Expired` and must be durably marked in the same
    /// write transaction that reclaims or reports its expiry.
    pub(crate) fn state_at(&self, now: u64) -> StoredState<'_> {
        match self.durable_state() {
            StoredState::Held { environment, fence } if self.deadline().is_some_and(|deadline| now >= deadline) => {
                StoredState::Expired { environment, fence }
            }
            other => other,
        }
    }

    /// Whether this record is currently live in durable state (`expired_ms == None`) but has
    /// reached its deadline at `now` and must be durably expired by a write transaction.
    pub(crate) fn needs_durable_expiry(&self, now: u64) -> bool {
        matches!(self.durable_state(), StoredState::Held { .. })
            && matches!(self.state_at(now), StoredState::Expired { .. })
    }
}

fn expired_reply(allow_expired: bool, environment: &str, fence: Option<Fence>) -> Reply {
    if allow_expired {
        Reply::Expired {
            environment: environment.to_owned(),
            fence,
        }
    } else {
        Reply::Withdrawn
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Reply {
    Withdrawn,
    Waiting {
        verdicts: BTreeMap<String, Verdict>,
    },
    Launch {
        target: Target,
        fence: Fence,
        verdicts: BTreeMap<String, Verdict>,
    },
    Held {
        environment: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        fence: Option<Fence>,
    },
    Expired {
        environment: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        fence: Option<Fence>,
    },
    Finished {
        environment: String,
        child: String,
    },
    #[serde(rename = "waiting")]
    Pending,
    RanLocally {
        environment: String,
    },
}

#[derive(Debug)]
pub(crate) enum Transition<'a> {
    Withdraw,
    /// Durably expires holds past their deadline (including this key) and returns `reply`.
    Expire(Reply),
    Save {
        project: &'a str,
        model: &'a str,
        decision: Decision,
        /// Present iff `decision.target.is_some()`.
        grant: Option<HoldGrant>,
    },
    /// Records the decision and ends the key in [`StoredState::RanLocally`], holding nothing.
    Local {
        project: &'a str,
        model: &'a str,
        environment: &'a str,
        decision: Decision,
    },
    Release {
        environment: String,
        child: &'a str,
    },
    Read(Reply),
}

impl Request {
    pub(crate) fn key(&self) -> &str {
        match self {
            Self::Reserve { key, .. }
            | Self::Finish { key, .. }
            | Self::Status { key, .. }
            | Self::NotStarted { key, .. } => key,
        }
    }
}

impl ThreadPolicy {
    /// Checks whether a set of live-candidate holds contains any unmigrated intermediate
    /// (`ebd5116`) hold whose original deadline cannot be proven or whose capacity may already
    /// have been reclaimed. When no intermediate hold is present, returns an empty audit.
    pub(crate) fn audit_intermediate_holds(
        &self,
        candidates: &[IntermediateCandidate],
        now: u64,
        max_known_granted_ms: Option<u64>,
    ) -> IntermediateAudit {
        let mut audit = IntermediateAudit::default();
        if !candidates.iter().any(IntermediateCandidate::is_intermediate) {
            return audit;
        }
        for c in candidates {
            if c.is_intermediate() {
                match &c.evidence_ttl {
                    Some(Ok(_)) => {}
                    Some(Err(reason)) => {
                        audit.missing_evidence.insert(c.key.clone(), reason.clone());
                        audit.reasons.push(format!(
                            "Intermediate hold '{}' has unusable recorded policy evidence ({reason}).",
                            c.key
                        ));
                    }
                    None => {
                        let reason = "missing recorded policy.hold_ttl_ms evidence".to_owned();
                        audit.missing_evidence.insert(c.key.clone(), reason.clone());
                        audit.reasons.push(format!(
                            "Intermediate hold '{}' has unusable recorded policy evidence ({reason}).",
                            c.key
                        ));
                    }
                }
            }
        }
        // Live-looking holds are those not past their resolved deadline (pre-lease rows without a
        // deadline count as live; missing-evidence intermediate rows are already flagged above).
        let live: Vec<&IntermediateCandidate> = candidates
            .iter()
            .filter(|c| {
                if c.is_intermediate() {
                    c.resolved_deadline().is_some_and(|deadline| now < deadline)
                } else {
                    c.expires_at_ms.is_none_or(|deadline| now < deadline)
                }
            })
            .collect();
        if !live.iter().any(|c| c.is_intermediate()) {
            return audit;
        }
        // 1. Detect clock rollback below an intermediate hold's original deadline after a later
        // grant already ran at or past that deadline.
        if let Some(max_g) = max_known_granted_ms {
            for h in &live {
                if h.is_intermediate()
                    && let Some(deadline) = h.resolved_deadline()
                    && max_g >= deadline
                {
                    audit.ambiguous_keys.insert(h.key.clone());
                    audit.reasons.push(format!(
                        "Intermediate hold '{}' has original deadline {deadline} <= a later grant time {max_g} (possible clock rollback after reclamation).",
                        h.key
                    ));
                }
            }
        }
        let limit_exceeded = |count: u32, limit: u32| (limit > 0 && count > limit) || (limit == 0 && count > 1);
        let to_u32 = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);

        // 2. Per-environment capacity and grant-time `evidence.held` consistency.
        let mut by_env: BTreeMap<&str, Vec<&IntermediateCandidate>> = BTreeMap::new();
        for h in &live {
            by_env.entry(h.environment.as_str()).or_default().push(*h);
        }
        for (env, group) in &by_env {
            if !group.iter().any(|h| h.is_intermediate()) {
                continue;
            }
            let count = to_u32(group.len());
            if let Some(env_cfg) = self.hosts.values().find_map(|host| host.environments.get(*env))
                && limit_exceeded(count, env_cfg.limit)
            {
                for h in group {
                    audit.ambiguous_keys.insert(h.key.clone());
                }
                audit.reasons.push(format!(
                    "Environment '{env}' has {count} live-looking holds exceeding limit {}.",
                    env_cfg.limit
                ));
            }
            if let Some(recorded_min) = group
                .iter()
                .filter_map(|h| h.recorded_limits.as_ref()?.env_limits.get(*env).copied())
                .min()
                && count > recorded_min
            {
                for h in group {
                    audit.ambiguous_keys.insert(h.key.clone());
                }
                audit.reasons.push(format!(
                    "Environment '{env}' has {count} live-looking holds exceeding recorded grant-time limit {recorded_min}."
                ));
            }
            for b in group {
                if !b.is_intermediate() {
                    continue;
                }
                let Some(held_map) = &b.recorded_held else {
                    continue;
                };
                let earlier: Vec<&str> = group
                    .iter()
                    .filter(|a| {
                        a.key != b.key
                            && match (a.fence, b.fence) {
                                (Some(af), Some(bf)) => af < bf,
                                _ => a.granted_ms < b.granted_ms,
                            }
                    })
                    .map(|a| a.key.as_str())
                    .collect();
                let earlier_count = to_u32(earlier.len());
                let recorded = held_map.get(*env).copied().unwrap_or(0);
                if recorded < earlier_count {
                    audit.ambiguous_keys.insert(b.key.clone());
                    for k in &earlier {
                        audit.ambiguous_keys.insert((*k).to_owned());
                    }
                    audit.reasons.push(format!(
                        "Intermediate hold '{}' on '{env}' recorded {recorded} held slot(s) at grant time, fewer than the {earlier_count} earlier live-looking hold(s) [{}].",
                        b.key,
                        earlier.join(", ")
                    ));
                }
            }
        }

        // 3. Per-host capacity (current policy and recorded policy limits).
        for (host_name, host) in &self.hosts {
            let group: Vec<&IntermediateCandidate> = live
                .iter()
                .copied()
                .filter(|h| host.environments.contains_key(&h.environment))
                .collect();
            if !group.iter().any(|h| h.is_intermediate()) {
                continue;
            }
            let count = to_u32(group.len());
            if limit_exceeded(count, host.limit) {
                for h in &group {
                    audit.ambiguous_keys.insert(h.key.clone());
                }
                audit.reasons.push(format!(
                    "Host '{host_name}' has {count} live-looking holds exceeding limit {}.",
                    host.limit
                ));
            }
        }
        let mut recorded_hosts: BTreeMap<String, (u32, BTreeSet<String>)> = BTreeMap::new();
        for h in &live {
            if let Some(limits) = &h.recorded_limits {
                for (host_name, (lim, envs)) in &limits.host_limits {
                    recorded_hosts
                        .entry(host_name.clone())
                        .and_modify(|(cur_lim, cur_envs)| {
                            *cur_lim = (*cur_lim).min(*lim);
                            cur_envs.extend(envs.iter().cloned());
                        })
                        .or_insert_with(|| (*lim, envs.clone()));
                }
            }
        }
        for (host_name, (lim, envs)) in &recorded_hosts {
            let group: Vec<&IntermediateCandidate> =
                live.iter().copied().filter(|h| envs.contains(&h.environment)).collect();
            if !group.iter().any(|h| h.is_intermediate()) {
                continue;
            }
            let count = to_u32(group.len());
            if count > *lim {
                for h in &group {
                    audit.ambiguous_keys.insert(h.key.clone());
                }
                audit.reasons.push(format!(
                    "Host '{host_name}' has {count} live-looking holds exceeding recorded grant-time limit {lim}."
                ));
            }
        }

        // 4. Per-provider capacity (current policy and recorded policy limits).
        let mut by_provider: BTreeMap<&str, Vec<&IntermediateCandidate>> = BTreeMap::new();
        for h in &live {
            by_provider.entry(provider_of(&h.model)).or_default().push(*h);
        }
        for (provider, group) in &by_provider {
            if !group.iter().any(|h| h.is_intermediate()) {
                continue;
            }
            let count = to_u32(group.len());
            if let Some(&lim) = self.providers.get(*provider)
                && limit_exceeded(count, lim)
            {
                for h in group {
                    audit.ambiguous_keys.insert(h.key.clone());
                }
                audit.reasons.push(format!(
                    "Provider '{provider}' has {count} live-looking holds exceeding limit {lim}."
                ));
            }
            if let Some(recorded_min) = group
                .iter()
                .filter_map(|h| h.recorded_limits.as_ref()?.provider_limits.get(*provider).copied())
                .min()
                && count > recorded_min
            {
                for h in group {
                    audit.ambiguous_keys.insert(h.key.clone());
                }
                audit.reasons.push(format!(
                    "Provider '{provider}' has {count} live-looking holds exceeding recorded grant-time limit {recorded_min}."
                ));
            }
        }

        audit
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "transition keeps all inputs explicit so the core stays pure and clock-free"
    )]
    pub(crate) fn transition<'a>(
        &self,
        request: &'a Request,
        record: Option<Record>,
        child_owner: Option<&str>,
        holds: &Holds,
        last_fence: Fence,
        now: u64,
        stale_ms: u64,
        clock_skew_ms: u64,
    ) -> Result<Transition<'a>, &'static str> {
        let key = request.key();
        if key.is_empty() || key.trim() != key || key.len() > 200 {
            return Err("Supply a stable request key of 1 to 200 bytes without surrounding whitespace.");
        }
        if let Request::Reserve { local: Some(local), .. } = request
            && (local.is_empty() || local.trim() != local || local.len() > 200)
        {
            return Err("Name the local environment in 1 to 200 bytes without surrounding whitespace.");
        }
        if let Some(saved) = record {
            if let Request::Reserve { project, model, .. } = request
                && (project != &saved.project || model != &saved.model)
            {
                return Err("This key belongs to a different project or model.");
            }
            if let Request::Status { allow_expired, .. } = request {
                return Ok(Transition::Read(match saved.read_state_at(now) {
                    StoredState::Withdrawn => Reply::Withdrawn,
                    StoredState::RanLocally { environment } => Reply::RanLocally {
                        environment: environment.to_owned(),
                    },
                    StoredState::Held { environment, fence } => Reply::Held {
                        environment: environment.to_owned(),
                        fence,
                    },
                    StoredState::Expired { environment, fence } => {
                        expired_reply(allow_expired.unwrap_or(false), environment, fence)
                    }
                    StoredState::Finished { environment, child } => Reply::Finished {
                        environment: environment.to_owned(),
                        child: child.to_owned(),
                    },
                    StoredState::Waiting => Reply::Pending,
                }));
            }
            let durable = saved.durable_state();
            let state = saved.state_at(now);
            if let Request::NotStarted { environment, fence, .. } = request {
                return match state {
                    StoredState::RanLocally { .. } => Err(LEFT_LOCAL),
                    StoredState::Expired { .. } => Err(HOLD_EXPIRED),
                    StoredState::Withdrawn => {
                        if saved.environment.as_ref() != Some(environment) || saved.child.is_some() {
                            return Err("Only the assigned machine can return an unused permit.");
                        }
                        if fence.is_some_and(|got| saved.fence != Some(got)) {
                            return Err(STALE_FENCE);
                        }
                        Ok(Transition::Read(Reply::Withdrawn))
                    }
                    StoredState::Held {
                        environment: held_env,
                        fence: hold_fence,
                    } => {
                        if held_env != environment {
                            return Err("Only the assigned machine can return an unused permit.");
                        }
                        if fence.is_some_and(|got| hold_fence != Some(got)) {
                            return Err(STALE_FENCE);
                        }
                        Ok(Transition::Withdraw)
                    }
                    StoredState::Waiting | StoredState::Finished { .. } => {
                        Err("Only the assigned machine can return an unused permit.")
                    }
                };
            }
            if let Request::Finish { child, fence, .. } = request {
                let (environment, prior) = match state {
                    StoredState::Withdrawn => return Err("A withdrawn permit has no child."),
                    StoredState::RanLocally { .. } => return Err(LEFT_LOCAL),
                    StoredState::Waiting => return Err("A waiting request has no child to finish."),
                    StoredState::Expired { .. } => return Err(HOLD_EXPIRED),
                    StoredState::Held { environment, .. } => (environment, None),
                    StoredState::Finished { environment, child } => (environment, Some(child)),
                };
                if fence.is_some_and(|got| saved.fence != Some(got)) {
                    return Err(STALE_FENCE);
                }
                if child.trim() != child
                    || child.is_empty()
                    || child_owner.is_some_and(|owner| owner != key)
                    || prior.is_some_and(|prior| prior != child)
                {
                    return Err("Supply a unique terminal child ID without surrounding whitespace.");
                }
                return Ok(Transition::Release {
                    environment: environment.to_owned(),
                    child,
                });
            }
            let allow_expired = match request {
                Request::Reserve { allow_expired, .. } => allow_expired.unwrap_or(false),
                _ => false,
            };
            match state {
                StoredState::Withdrawn => return Ok(Transition::Read(Reply::Withdrawn)),
                StoredState::RanLocally { environment } => {
                    return Ok(Transition::Read(Reply::RanLocally {
                        environment: environment.to_owned(),
                    }));
                }
                StoredState::Held { environment, fence } => {
                    return Ok(Transition::Read(Reply::Held {
                        environment: environment.to_owned(),
                        fence,
                    }));
                }
                StoredState::Expired { environment, fence } => {
                    let reply = expired_reply(allow_expired, environment, fence);
                    if matches!(durable, StoredState::Expired { .. }) {
                        return Ok(Transition::Read(reply));
                    }
                    return Ok(Transition::Expire(reply));
                }
                StoredState::Finished { environment, child } => {
                    return Ok(Transition::Read(Reply::Finished {
                        environment: environment.to_owned(),
                        child: child.to_owned(),
                    }));
                }
                // A reserve for a waiting key decides again below.
                StoredState::Waiting => {}
            }
        }
        let Request::Reserve {
            project,
            model,
            samples,
            local,
            ..
        } = request
        else {
            return Err("Unknown thread key.");
        };
        let (provider, slug) = model
            .split_once('/')
            .filter(|(p, s)| !p.is_empty() && !s.is_empty())
            .ok_or("Name the provider and model as provider/model.")?;
        let mut decision = self.decide(&Inputs {
            project,
            provider,
            model: slug,
            samples,
            held: &holds.environments,
            provider_held: &holds.providers,
            now,
            stale_ms,
        });
        if self.clock_skew_exceeded(clock_skew_ms) {
            decision.target = None;
            for verdict in decision.verdicts.values_mut() {
                if !matches!(*verdict, Verdict::Disabled | Verdict::Restricted | Verdict::Missing) {
                    *verdict = Verdict::Stale;
                }
            }
        }
        Ok(match local {
            Some(environment)
                if decision
                    .target
                    .as_ref()
                    .is_none_or(|t| &t.environment_id == environment) =>
            {
                Transition::Local {
                    project,
                    model,
                    environment,
                    decision,
                }
            }
            _ => {
                let grant = decision.target.as_ref().map(|_| HoldGrant {
                    granted_ms: now,
                    expires_at_ms: now.saturating_add(self.hold_ttl_ms.get()),
                    fence: last_fence.next(),
                });
                Transition::Save {
                    project,
                    model,
                    decision,
                    grant,
                }
            }
        })
    }
}

const LEFT_LOCAL: &str = "This key was left to its own machine and holds no permit.";
const HOLD_EXPIRED: &str = "This hold has expired.";
const STALE_FENCE: &str = "This report carries a stale fence.";

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn guest_changes_never_grant_more_than_current_headroom(
            cores in 1u32..65, percent in 0u32..102, mb in 1u32..65536,
            active in 0u32..6, reserved in 0u32..6, observed in 80u64..105,
            healthy in prop::bool::ANY, linked in prop::bool::ANY,
        ) {
            let policy: ThreadPolicy = toml::from_str(r#"
                cores_per_thread=2
                mb_per_thread=2000
                [hosts.example]
                limit=6
                [hosts.example.environments.vm]
                limit=8
                protect_cores=1
                protect_mb=1000
                projects=["repo"]
            "#).expect("valid policy");
            let sample = Sample {at_ms:observed, active,cpu_count:cores,cpu_used_percent:percent,
                available_mb:mb,healthy,projects:BTreeMap::from([("repo".into(),"p".into())]),
                models:BTreeSet::from(["provider/model".into()])};
            let mut samples = BTreeMap::new();
            if linked {samples.insert("vm".into(),sample);}
            let held = BTreeMap::from([("vm".into(),reserved)]);
            let provider_held = BTreeMap::new();
            let inputs = Inputs{project:"repo",provider:"provider",model:"model",samples:&samples,held:&held,provider_held:&provider_held,now:100,stale_ms:15};
            let result=policy.decide(&inputs);
            let needed=reserved+1;
            let fits=linked && healthy && (86..=100).contains(&observed)
                && needed<=6 && needed+active<=8 && mb>=1000+2000*needed
                && cores*100>=cores*percent+100*(1+2*needed);
            prop_assert_eq!(result.target.is_some(), fits);
            prop_assert!(policy.decide(&Inputs{project:"other",..inputs}).target.is_none(), "incompatible request");
            prop_assert!(policy.decide(&Inputs{model:"absent",..inputs}).target.is_none(), "incompatible request");
        }
    }

    fn idle_samples(models: &[&str]) -> BTreeMap<String, Sample> {
        let sample = Sample {
            at_ms: 100,
            active: 0,
            cpu_count: 8,
            cpu_used_percent: 10,
            available_mb: 8000,
            healthy: true,
            projects: BTreeMap::from([("repo".into(), "proj-id".into())]),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
        };
        BTreeMap::from([("east".into(), sample.clone()), ("west".into(), sample)])
    }

    #[test]
    fn provider_of_extracts_prefix_or_whole_string() {
        assert_eq!(provider_of("provider-a/model-a"), "provider-a");
        assert_eq!(provider_of("provider-b/nested/model-b"), "provider-b");
        assert_eq!(provider_of("acme"), "acme");
    }

    #[test]
    fn provider_cap_blocks_across_idle_environments_and_leaves_unconfigured_providers_uncapped() {
        let policy: ThreadPolicy = toml::from_str(
            r#"
            cores_per_thread = 1
            mb_per_thread = 1000
            [providers]
            acme = 2
            blocked = 0
            [hosts.rack]
            limit = 6
            [hosts.rack.environments.east]
            limit = 3
            protect_cores = 0
            protect_mb = 0
            projects = ["repo"]
            [hosts.rack.environments.west]
            limit = 3
            protect_cores = 0
            protect_mb = 0
            projects = ["repo"]
            "#,
        )
        .expect("valid policy");
        let samples = idle_samples(&["acme/model-a", "other/model-b", "blocked/model-c"]);

        // limit = 0 blocks every grant for that provider.
        let blocked_req = Request::Reserve {
            key: "b1".into(),
            project: "repo".into(),
            model: "blocked/model-c".into(),
            samples: samples.clone(),
            local: None,
            allow_expired: None,
        };
        let blocked = policy
            .transition(&blocked_req, None, None, &Holds::default(), Fence(0), 100, 50, 0)
            .expect("valid reserve");
        let Transition::Save { decision, grant, .. } = blocked else {
            panic!("expected waiting save, got {blocked:?}");
        };
        assert_eq!(grant, None);
        assert_eq!(decision.target, None);
        assert_eq!(
            decision.verdicts,
            BTreeMap::from([
                ("east".into(), Verdict::ProviderLimit),
                ("west".into(), Verdict::ProviderLimit),
            ])
        );

        // Two holds on acme across east and west hit the fleet-wide cap of 2.
        let mut holds = Holds::default();
        holds.add("east".into(), "acme/model-a");
        holds.add("west".into(), "acme/model-a");

        // 3rd acme reserve waits with ProviderLimit even though both environments have 2 free slots.
        let capped_req = Request::Reserve {
            key: "a3".into(),
            project: "repo".into(),
            model: "acme/model-a".into(),
            samples: samples.clone(),
            local: None,
            allow_expired: None,
        };
        let capped = policy
            .transition(&capped_req, None, None, &holds, Fence(2), 100, 50, 0)
            .expect("valid reserve");
        let Transition::Save { decision, grant, .. } = capped else {
            panic!("expected waiting save, got {capped:?}");
        };
        assert_eq!(grant, None);
        assert_eq!(decision.target, None);
        assert_eq!(
            decision.verdicts,
            BTreeMap::from([
                ("east".into(), Verdict::ProviderLimit),
                ("west".into(), Verdict::ProviderLimit),
            ])
        );

        // With `local`, a capped provider grants no remote slot and leaves work to the caller.
        let local_capped_req = Request::Reserve {
            key: "a3-local".into(),
            project: "repo".into(),
            model: "acme/model-a".into(),
            samples: samples.clone(),
            local: Some("laptop".into()),
            allow_expired: None,
        };
        let local_capped = policy
            .transition(&local_capped_req, None, None, &holds, Fence(2), 100, 50, 0)
            .expect("valid local reserve");
        let Transition::Local {
            environment, decision, ..
        } = local_capped
        else {
            panic!("expected local transition, got {local_capped:?}");
        };
        assert_eq!(environment, "laptop");
        assert_eq!(decision.target, None);
        assert_eq!(
            decision.verdicts,
            BTreeMap::from([
                ("east".into(), Verdict::ProviderLimit),
                ("west".into(), Verdict::ProviderLimit),
            ])
        );

        // Unconfigured provider still gets granted.
        let unconfigured_req = Request::Reserve {
            key: "o1".into(),
            project: "repo".into(),
            model: "other/model-b".into(),
            samples,
            local: None,
            allow_expired: None,
        };
        let unconfigured = policy
            .transition(&unconfigured_req, None, None, &holds, Fence(2), 100, 50, 0)
            .expect("valid reserve");
        let Transition::Save { decision, grant, .. } = unconfigured else {
            panic!("expected launch save, got {unconfigured:?}");
        };
        assert_eq!(
            grant,
            Some(HoldGrant {
                granted_ms: 100,
                expires_at_ms: 100 + DEFAULT_HOLD_TTL_MS,
                fence: Fence(3),
            })
        );
        assert_eq!(
            decision.target.as_ref().map(|t| t.environment_id.as_str()),
            Some("east")
        );
    }

    #[test]
    fn policy_without_providers_parses_with_empty_provider_caps() {
        let policy: ThreadPolicy = toml::from_str(
            r#"
            cores_per_thread = 1
            mb_per_thread = 1000
            [hosts.rack]
            limit = 2
            [hosts.rack.environments.east]
            limit = 2
            protect_cores = 0
            protect_mb = 0
            projects = ["repo"]
            "#,
        )
        .expect("policy without [providers] parses");
        assert!(policy.providers.is_empty());
        assert!(policy.valid_providers());
    }
}

#[cfg(test)]
#[path = "threads_props.rs"]
mod props;
