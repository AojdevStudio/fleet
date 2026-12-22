//! What a job is and the states it moves through.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::decision::Exclusion;
use super::ids::{ClassName, CommitHash, Fence, IdempotencyKey, MachineId, Principal, ProjectName, RepoUrl, TreeHash};
use super::machine::TrustClass;
use super::units::{Bytes, Demand, Timestamp};

/// Whether a job may run a second time after its first attempt is lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RetryClass {
    /// Running it twice is safe. A lost attempt is queued again.
    Idempotent,
    /// Running it twice could repeat consequential work. A lost attempt waits for confirmation.
    AtMostOnce,
}

/// A job's priority. Higher runs first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Priority(pub u8);

/// The exact source a job runs on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRef {
    /// The repository's remote.
    pub repo: RepoUrl,
    /// The snapshot commit.
    pub commit: CommitHash,
    /// The snapshot's tree hash, which the worker checks on disk before the command runs.
    pub tree: TreeHash,
    /// The size of the Git bundle the client uploads, used to estimate transfer time.
    pub bundle: Bytes,
}

/// Who submitted a job, and from which machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submitter {
    /// The person or agent.
    pub who: Principal,
    /// The machine the submission came from.
    pub machine: MachineId,
}

/// One command to run, with its class, source and limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSpec {
    /// The client's key for this submission.
    pub key: IdempotencyKey,
    /// The workload class.
    pub class: ClassName,
    /// The trust class of machine this job requires. Required, with no default.
    pub trust: TrustClass,
    /// The program and its arguments.
    pub command: Vec<String>,
    /// The source to check out, if the job needs one.
    pub source: Option<SourceRef>,
    /// The project, if any.
    pub project: Option<ProjectName>,
    /// Who submitted it.
    pub submitter: Submitter,
    /// Whether a lost attempt may run again.
    pub retry: RetryClass,
    /// The job's priority.
    pub priority: Priority,
    /// A demand that replaces the class's default.
    pub demand_override: Option<Demand>,
    /// Paths the worker returns.
    pub artifacts: Vec<String>,
}

/// How an attempt ended, as the worker reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExitStatus {
    /// The command exited with this code. Zero is success.
    Code(i32),
    /// A signal ended the command.
    Signal(i32),
    /// The worker's cache lacked a commit the bundle builds on, so the command never ran.
    SourceUnavailable,
    /// The files checked out on the worker did not match the snapshot's tree, so the command
    /// never ran. Sending the source again would not help.
    SourceMismatch,
    /// The worker never started the command. The job is queued again.
    NotStarted,
    /// The worker stopped the command because its own copy of the lease ran out. This is not a
    /// result: an `Idempotent` job is queued again. A worker never stops an `AtMostOnce` job for
    /// its lease, so such a report counts as a failure that is never repeated.
    LeaseLost,
}

impl ExitStatus {
    /// Whether the worker never started the command for this attempt.
    #[must_use]
    pub const fn never_ran(self) -> bool {
        matches!(
            self,
            ExitStatus::NotStarted | ExitStatus::SourceUnavailable | ExitStatus::SourceMismatch
        )
    }
}

/// Whether the worker cleaned up the attempt's processes and files cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupOutcome {
    /// Every tagged process exited and the worktree, job folder, and marker were removed.
    Clean,
    /// Cleanup failed, with a sentence explaining why.
    Failed {
        /// What failed during cleanup.
        reason: String,
    },
}

impl CleanupOutcome {
    /// Resolves an optional wire cleanup field fail-closed.
    ///
    /// An older worker that omits `cleanup` is treated as failed unless `exit.never_ran()` is true.
    #[must_use]
    pub fn resolve_wire(exit: ExitStatus, reported: Option<CleanupOutcome>) -> CleanupOutcome {
        match reported {
            Some(outcome) => outcome,
            None if exit.never_ran() => CleanupOutcome::Clean,
            None => CleanupOutcome::Failed {
                reason: "The worker sent a finish report without a cleanup outcome.".to_owned(),
            },
        }
    }
}

/// Why a job went back to the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequeueCause {
    /// The assigned attempt did not start in time.
    NeverStarted,
    /// The worker reported that the attempt never started.
    WorkerNotStarted,
    /// The lease of an `Idempotent` attempt ran out.
    LeaseExpired,
    /// A person stated that the attempt did not run.
    ResolvedNotRun,
    /// The operator removed the machine.
    MachineForgotten,
    /// The configuration changed before the attempt started, and the job would not go to that
    /// machine under the new one.
    ConfigurationChanged,
}

impl fmt::Display for RequeueCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RequeueCause::NeverStarted => "The assigned attempt did not start in time.",
            RequeueCause::WorkerNotStarted => "The worker reported that the attempt never started.",
            RequeueCause::LeaseExpired => "The attempt's lease ran out.",
            RequeueCause::ResolvedNotRun => "A person stated that the attempt did not run.",
            RequeueCause::MachineForgotten => "The operator removed the machine.",
            RequeueCause::ConfigurationChanged => "The changed configuration no longer allows its machine.",
        })
    }
}

/// Why a job is waiting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WaitReason {
    /// The job was submitted and has not been placed yet.
    Submitted,
    /// The job went back to the queue and has not been placed again yet.
    Retrying(RequeueCause),
    /// The fleet has no machines.
    NoMachines,
    /// No machine passed. This is the machine that came closest, and what stopped it.
    Blocked {
        /// The machine that came closest.
        machine: MachineId,
        /// What stopped it.
        exclusion: Exclusion,
    },
}

impl fmt::Display for WaitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WaitReason::Submitted => f.write_str("The job has not been placed yet."),
            WaitReason::Retrying(cause) => write!(f, "{cause} The job waits to be placed again."),
            WaitReason::NoMachines => f.write_str("The fleet has no machines."),
            WaitReason::Blocked { machine, exclusion } => write!(f, "{machine}: {exclusion}"),
        }
    }
}

/// Where a job is in its life.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobState {
    /// Waiting for a machine.
    Queued {
        /// When it entered the queue. Aging counts from here.
        since: Timestamp,
        /// Why it waits.
        reason: WaitReason,
    },
    /// Assigned to a machine and not started yet.
    Leased {
        /// The machine.
        machine: MachineId,
        /// The attempt's fence.
        fence: Fence,
        /// The attempt must start by this time.
        expires: Timestamp,
    },
    /// Running on a machine under a lease.
    Running {
        /// The machine.
        machine: MachineId,
        /// The attempt's fence.
        fence: Fence,
        /// The lease runs out at this time unless a heartbeat renews it.
        expires: Timestamp,
    },
    /// The attempt with this fence exited with code zero.
    Succeeded {
        /// The accepted attempt.
        fence: Fence,
    },
    /// The attempt with this fence failed.
    Failed {
        /// The accepted attempt.
        fence: Fence,
        /// How it ended.
        exit: ExitStatus,
    },
    /// A person stated that the attempt with this fence ran. Its result never arrived.
    RanNoResult {
        /// The attempt.
        fence: Fence,
    },
    /// Someone cancelled the job.
    Cancelled,
    /// An `AtMostOnce` attempt lost its lease. Fleet does not know whether it ran.
    NeedsConfirmation {
        /// The machine.
        machine: MachineId,
        /// The attempt's fence.
        fence: Fence,
    },
}

impl JobState {
    /// Whether the job has ended and will never change again.
    #[must_use]
    pub fn is_final(&self) -> bool {
        match self {
            JobState::Succeeded { .. }
            | JobState::Failed { .. }
            | JobState::RanNoResult { .. }
            | JobState::Cancelled => true,
            JobState::Queued { .. }
            | JobState::Leased { .. }
            | JobState::Running { .. }
            | JobState::NeedsConfirmation { .. } => false,
        }
    }
}
