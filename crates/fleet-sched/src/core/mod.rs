//! The pure scheduling core.
//!
//! Every scheduling rule lives here as a pure function over plain data. Nothing here reads a
//! clock or does I/O. Time arrives as a [`Timestamp`] on each call.
//!
//! - [`place`] applies the admission checks and the choice rule to one job.
//! - [`Scheduler::apply`] is the state machine over [`Event`]s. It returns the [`Effect`]s the
//!   service carries out.

pub mod auth;
pub mod board;
mod class;
mod decision;
mod event;
mod ids;
mod job;
mod ledger;
mod machine;
mod place;
mod policy;
mod scheduler;
pub mod threads;
mod units;

pub use class::{ClassSpec, ClassTable, Needs, ProbeCommand, Split};
pub use decision::{
    Check, Decision, Exclusion, Fit, FleetView, HealthProblem, Incompatibility, JobRequest, MachineView, NotPermitted,
    PlaceInputs, Verdict,
};
pub use event::{Admission, Effect, Event, Ignored, Outcome, Refusal, SubmitError};
pub use ids::{
    AttemptId, AttemptIdError, Capability, ClassName, CommitHash, Fence, HostId, IdempotencyKey, JobId, MachineId,
    Principal, ProjectName, RepoUrl, TreeHash, Volume,
};
pub use job::{
    CleanupOutcome, ExitStatus, JobSpec, JobState, Priority, RequeueCause, RetryClass, SourceRef, Submitter, WaitReason,
};
pub use ledger::{Assignment, Claim, Quarantine, Reservation, ReservationPhase};
pub use machine::{
    Allowed, Arch, Gpu, GpuKind, HealthLimits, HostBudget, MachineSpec, Observation, Os, PlacementMode, Pressure,
    Scope, Stamped, TrustClass,
};
pub use place::place;
pub use policy::Policy;
pub use scheduler::{Config, JobRecord, Scheduler};
pub use units::{
    Bytes, BytesPerSec, Demand, DurationMs, Interval, LoadPerCore, Mib, MilliCores, Permille, SpeedFactor, Timestamp,
    Usage,
};
