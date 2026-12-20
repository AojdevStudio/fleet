//! What the scheduler hears ([`Event`]) and what it asks the service to do ([`Effect`]).

use serde::{Deserialize, Serialize};

use super::decision::Decision;
use super::ids::{AttemptId, ClassName, IdempotencyKey, JobId, MachineId, Principal};
use super::job::{CleanupOutcome, ExitStatus, JobSpec, RequeueCause};
use super::machine::Observation;
use super::units::{Demand, Timestamp};

/// Something that happened. The service stamps each event with the scheduler's time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Event {
    /// A client submits a job.
    Submit(JobSpec),
    /// A machine's worker reports an observation.
    Observe(MachineId, Observation),
    /// Time passed. Expire what ran out, then place queued jobs.
    Tick,
    /// Time passed. Expire pending starts and lapsed leases without running placement.
    Expire,
    /// A recorded placement of an attempt onto a machine, logged by the service so replay keeps
    /// historical assignments on their original machine regardless of configuration changes.
    Assigned {
        /// The assigned attempt.
        attempt: AttemptId,
        /// The machine chosen when the attempt was placed.
        machine: MachineId,
        /// The demand reserved for the attempt.
        demand: Demand,
        /// The start deadline.
        start_by: Timestamp,
        /// The stored placement decision for `explain`, when recorded.
        #[serde(default)]
        decision: Option<Box<Decision>>,
    },
    /// A worker asks to start an assigned attempt. It runs the command only if the answer is
    /// [`Effect::StartAccepted`].
    Started(AttemptId),
    /// A worker renews a running attempt's lease.
    Heartbeat(AttemptId),
    /// A worker reports how an attempt ended.
    Finished {
        /// The attempt.
        attempt: AttemptId,
        /// How it ended.
        exit: ExitStatus,
        /// Whether cleanup succeeded or failed.
        cleanup: CleanupOutcome,
    },
    /// Failed cleanup opened a quarantine on a machine, carrying its full identity and charged
    /// demand so replay reproduces the exact quarantine regardless of configuration changes.
    OpenQuarantine {
        /// The quarantined machine.
        machine: MachineId,
        /// The attempt whose cleanup failed.
        attempt: AttemptId,
        /// The demand held charged on the machine while the quarantine stays open.
        demand: Demand,
        /// Why cleanup failed.
        reason: String,
    },
    /// Someone cancels a job.
    Cancel(JobId),
    /// A person states whether an attempt that needs confirmation ran.
    Resolve {
        /// The job.
        job: JobId,
        /// Whether the attempt ran.
        ran: bool,
    },
    /// An operator clears an open quarantine on a machine.
    ClearQuarantine {
        /// The quarantined machine.
        machine: MachineId,
        /// The attempt whose failed cleanup opened the quarantine.
        attempt: AttemptId,
        /// The authenticated operator who cleared the quarantine.
        operator: Principal,
    },
    /// The operator removed a machine for good.
    Forget(MachineId),
    /// The scheduler started again after a stop. Every lease gets one more period.
    Restarted,
}

/// Whether a submit made a new job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Admission {
    /// A new job.
    New,
    /// The key matched an existing job, which the client gets back.
    Existing,
}

/// Why a submit was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "kebab-case")]
pub enum SubmitError {
    /// The class is not in the class table.
    #[error("The class {0} is not in the class table.")]
    UnknownClass(ClassName),
}

/// Why the scheduler refused a worker's message about an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Refusal {
    /// The scheduler has no such job.
    UnknownJob,
    /// The job was cancelled. Do not run or continue the attempt.
    Cancelled,
    /// The attempt is not the job's current attempt, or the job is not in a state that takes
    /// this message. Do not run or continue the attempt.
    NotCurrent,
    /// The attempt's lease lapsed. An `Idempotent` attempt stops. An `AtMostOnce` attempt
    /// finishes and reports its result.
    LeaseLapsed,
    /// The job already has an accepted result. Nothing changed.
    AlreadyRecorded,
}

/// Why the scheduler made no change for an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ignored {
    /// The machine is not in the fleet.
    UnknownMachine(MachineId),
    /// The scheduler has no such job.
    UnknownJob(JobId),
    /// The job has already ended.
    JobEnded(JobId),
    /// The job does not need confirmation.
    NothingToResolve(JobId),
    /// The machine has no open quarantine for this attempt.
    NoQuarantine {
        /// The machine.
        machine: MachineId,
        /// The attempt.
        attempt: AttemptId,
    },
}

/// The job's accepted outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// The command exited with code zero.
    Succeeded,
    /// The attempt failed.
    Failed(ExitStatus),
    /// A person stated that the attempt ran. Its result never arrived.
    RanNoResult,
}

/// What the service must do or answer after an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Effect {
    /// Answer the submitter: the job is accepted.
    Accepted {
        /// The submission's key.
        key: IdempotencyKey,
        /// The job.
        job: JobId,
        /// Whether the job is new.
        admission: Admission,
    },
    /// Answer the submitter: the job is refused.
    Rejected {
        /// The submission's key.
        key: IdempotencyKey,
        /// Why.
        reason: SubmitError,
    },
    /// Give this attempt to the machine's worker. Its reservation already counts.
    Assign {
        /// The attempt.
        attempt: AttemptId,
        /// The machine.
        machine: MachineId,
        /// The demand reserved for it.
        demand: Demand,
        /// The attempt must start by this time.
        start_by: Timestamp,
    },
    /// Answer the worker: run the attempt, under a lease that runs out at `lease_until`.
    StartAccepted {
        /// The attempt.
        attempt: AttemptId,
        /// When the lease runs out.
        lease_until: Timestamp,
    },
    /// Answer the worker: the lease is renewed.
    LeaseRenewed {
        /// The attempt.
        attempt: AttemptId,
        /// When the lease runs out.
        lease_until: Timestamp,
    },
    /// Answer the worker: the message was refused.
    Refused {
        /// The attempt the message was about.
        attempt: AttemptId,
        /// Why.
        refusal: Refusal,
    },
    /// The job's result is accepted. No other result of this job will be.
    ResultAccepted {
        /// The attempt whose result counts.
        attempt: AttemptId,
        /// The result.
        outcome: Outcome,
    },
    /// The job went back to the queue. Its next attempt gets a higher fence.
    Requeued {
        /// The job.
        job: JobId,
        /// Why.
        cause: RequeueCause,
    },
    /// An `AtMostOnce` attempt lost its lease. It needs the worker's report or a person's word.
    NeedsConfirmation {
        /// The attempt.
        attempt: AttemptId,
        /// The machine.
        machine: MachineId,
    },
    /// Tell the machine's worker to stop the attempt.
    StopAttempt {
        /// The attempt.
        attempt: AttemptId,
        /// The machine.
        machine: MachineId,
    },
    /// A reservation ended. The worker found nothing of the attempt left.
    Released {
        /// The attempt.
        attempt: AttemptId,
        /// The machine.
        machine: MachineId,
    },
    /// Failed cleanup opened a quarantine on `machine`.
    Quarantined {
        /// The quarantined machine.
        machine: MachineId,
        /// The attempt whose cleanup failed.
        attempt: AttemptId,
        /// The demand held charged on the machine while the quarantine stays open.
        demand: Demand,
        /// Why cleanup failed.
        reason: String,
    },
    /// An operator cleared an open quarantine on `machine`.
    QuarantineCleared {
        /// The machine.
        machine: MachineId,
        /// The attempt.
        attempt: AttemptId,
        /// The authenticated operator who cleared it.
        operator: Principal,
    },
    /// The job is cancelled.
    Cancelled {
        /// The job.
        job: JobId,
    },
    /// The event changed nothing.
    Ignored(Ignored),
}
