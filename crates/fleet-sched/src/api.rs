//! The JSON shapes of the HTTP API, shared by the service, the worker and the client.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::config::ClassListing;
use crate::core::{
    Admission, AttemptId, CleanupOutcome, Decision, Demand, DurationMs, ExitStatus, JobId, JobSpec, JobState,
    MachineId, Mib, MilliCores, Observation, Outcome, PlacementMode, ProbeCommand, Quarantine, Refusal, Timestamp,
    TrustClass, Volume,
};

/// The body of `POST /v1/jobs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitRequest {
    /// The job.
    pub spec: JobSpec,
}

/// The answer to `POST /v1/jobs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitResponse {
    /// The job.
    pub job: JobId,
    /// Whether the submission made a new job or matched an earlier one with the same key.
    pub admission: Admission,
}

/// One job as the client sees it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobView {
    /// The job.
    pub id: JobId,
    /// What was submitted.
    pub spec: JobSpec,
    /// When the service accepted it.
    pub submitted: Timestamp,
    /// Where it is now.
    pub state: JobState,
    /// The state in one sentence, including why a queued job waits.
    pub summary: String,
    /// Whether the job has ended for good.
    pub done: bool,
    /// The newest attempt, if there was one.
    pub attempt: Option<AttemptId>,
    /// The machine of the newest attempt, if any.
    pub machine: Option<MachineId>,
    /// The exit code `fleet run` and `fleet wait` end with, once the job is done.
    pub exit_code: Option<i32>,
}

/// The answer to `GET /v1/jobs/{id}/explain`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Explanation {
    /// The job.
    pub job: JobId,
    /// The newest decision, if the job was ever placed or tried.
    pub decision: Option<Decision>,
    /// One line per machine with its verdict, then the choice.
    pub lines: Vec<String>,
    /// Whether replaying `place` on the stored inputs gives the stored decision.
    pub replay_matches: Option<bool>,
}

/// One machine's capacity, as `GET /v1/capacity` reports it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineCapacity {
    /// The machine.
    pub machine: MachineId,
    /// Whether this machine is present in the current configuration.
    #[serde(default = "default_configured")]
    pub configured: bool,
    /// Its trust class, or `None` when the machine is not in the current configuration.
    pub trust: Option<TrustClass>,
    /// Whether the scheduler may choose this machine automatically, or `None` when unknown.
    pub placement: Option<PlacementMode>,
    /// Open quarantines holding this machine out of placement.
    pub quarantines: Vec<Quarantine>,
    /// Whether its newest observation is younger than the stale limit.
    pub fresh: bool,
    /// The age of its newest observation, if it ever reported.
    pub age: Option<DurationMs>,
    /// Whether it can take new work now: fresh, healthy and not overcommitted.
    pub ready: bool,
    /// Why it cannot take new work, as a sentence.
    pub problem: Option<String>,
    /// CPU free after outside load, the protected share and reservations.
    pub free_cpu: Option<MilliCores>,
    /// Memory free after unused reservations and the protected share.
    pub free_memory: Option<Mib>,
    /// The machine's core count.
    pub cores: MilliCores,
    /// The sum of every reservation on the machine.
    pub reserved: Demand,
    /// The attempts that hold a reservation here.
    pub reservations: Vec<AttemptId>,
    /// The newest observation, if any.
    pub observation: Option<Observation>,
}

fn default_configured() -> bool {
    true
}

/// The answer to `GET /v1/classes`.
pub type ClassList = Vec<ClassListing>;

/// The answer to `GET /v1/workers/{machine}/settings`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerSettings {
    /// Send an observation this often.
    pub observe_every: DurationMs,
    /// Renew a running attempt's lease this often.
    pub heartbeat_every: DurationMs,
    /// Report free space on these volumes.
    pub volumes: BTreeSet<Volume>,
}

/// An order to run one attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignOrder {
    /// The attempt.
    pub attempt: AttemptId,
    /// The job.
    pub spec: JobSpec,
    /// The class's probe for resources outside the process tree.
    pub probe: Option<ProbeCommand>,
}

/// The answer to `GET /v1/workers/{machine}/orders`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Orders {
    /// Attempts assigned to this machine that have not started.
    pub assign: Vec<AssignOrder>,
    /// Attempts this machine must stop.
    pub stop: Vec<AttemptId>,
}

/// The body of `POST /v1/attempts/{attempt}/finished`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinishedRequest {
    /// How the attempt ended.
    pub exit: ExitStatus,
    /// Whether the worker cleaned up the attempt cleanly. Absent from older workers, which the
    /// service resolves fail-closed.
    #[serde(default)]
    pub cleanup: Option<CleanupOutcome>,
}

/// The service's answer to a worker's message about an attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AttemptAnswer {
    /// Run the attempt. The lease runs out at `lease_until`. `now` is the service's time, so
    /// the worker can turn the lease into a local deadline.
    Run {
        /// When the lease runs out.
        lease_until: Timestamp,
        /// The service's time when it answered.
        now: Timestamp,
    },
    /// The lease is renewed.
    Renewed {
        /// When the lease runs out.
        lease_until: Timestamp,
        /// The service's time when it answered.
        now: Timestamp,
    },
    /// The result is accepted.
    Accepted {
        /// The job's outcome.
        outcome: Outcome,
    },
    /// The job went back to the queue.
    Requeued,
    /// The message was refused.
    Refused {
        /// Why.
        refusal: Refusal,
    },
}

/// One returned file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactFile {
    /// The path relative to the job's folder.
    pub path: String,
    /// Its size in bytes.
    pub size: u64,
    /// Its SHA-256, in hex.
    pub sha256: String,
    /// Whether the file was executable on the worker. The client restores that.
    #[serde(default)]
    pub executable: bool,
}

/// Everything one attempt returned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactManifest {
    /// The files, in upload order. A file's index here is its download index.
    pub files: Vec<ArtifactFile>,
    /// Named paths the worker could not return, each with the reason as a sentence.
    pub missing: Vec<String>,
}

/// Where a job's artifacts are.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ArtifactsView {
    /// The job names no artifacts, or it ended without an accepted run.
    None,
    /// The worker has not uploaded them yet.
    Pending,
    /// They are ready.
    Ready {
        /// The attempt that made them.
        attempt: AttemptId,
        /// The files.
        manifest: ArtifactManifest,
    },
}

/// A JSON error body. The text is a sentence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    /// What went wrong.
    pub error: String,
}

/// The exit code `fleet run` and `fleet wait` end with for a job in this state, once it ended.
#[must_use]
pub fn exit_code(state: &JobState) -> Option<i32> {
    match state {
        JobState::Succeeded { .. } | JobState::RanNoResult { .. } => Some(0),
        JobState::Failed { exit, .. } => Some(match exit {
            ExitStatus::Code(code) => *code,
            ExitStatus::Signal(signal) => 128_i32.saturating_add(*signal),
            // The worker stopped the command with SIGTERM.
            ExitStatus::LeaseLost => 128 + 15,
            ExitStatus::SourceUnavailable | ExitStatus::NotStarted => EXIT_SOURCE_UNAVAILABLE,
            ExitStatus::SourceMismatch => EXIT_SOURCE_MISMATCH,
        }),
        JobState::Cancelled => Some(EXIT_CANCELLED),
        JobState::NeedsConfirmation { .. } => Some(EXIT_NEEDS_CONFIRMATION),
        JobState::Queued { .. } | JobState::Leased { .. } | JobState::Running { .. } => None,
    }
}

/// The exit code when the worker could not get the job's source.
pub const EXIT_SOURCE_UNAVAILABLE: i32 = 75;
/// The exit code when the checked-out files did not match the snapshot.
pub const EXIT_SOURCE_MISMATCH: i32 = 65;
/// The exit code when someone cancelled the job.
pub const EXIT_CANCELLED: i32 = 125;
/// The exit code when the job needs a person to confirm whether it ran.
pub const EXIT_NEEDS_CONFIRMATION: i32 = 76;
/// The exit code when the client itself failed.
pub const EXIT_CLIENT_ERROR: i32 = 70;

/// Whether `path` names something inside the job's folder: relative, with no `.`, no `..` and
/// no empty parts.
#[must_use]
pub fn is_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}
