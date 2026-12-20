//! Reservations: capacity held on a machine for one attempt.

use serde::{Deserialize, Serialize};

use super::ids::{AttemptId, JobId, MachineId};
use super::units::{Demand, Timestamp};

/// Where a reservation is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReservationPhase {
    /// Assigned and not started. The reservation is dropped at `until` if the attempt has not
    /// started by then.
    Pending {
        /// The attempt must start by this time.
        until: Timestamp,
    },
    /// Started. The reservation ends on the first observation from its machine that no longer
    /// lists the attempt.
    Live,
}

/// Demand held on a machine for one attempt of a job, from assignment until the worker finds
/// nothing of that attempt left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    /// The attempt.
    pub attempt: AttemptId,
    /// The machine.
    pub machine: MachineId,
    /// What it holds.
    pub demand: Demand,
    /// Where it is in its life.
    pub phase: ReservationPhase,
}

/// Recorded facts of an assigned attempt that survive cancel, lease expiry, and observations
/// until the attempt's cleanup has been reconciled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assignment {
    /// The assigned attempt.
    pub attempt: AttemptId,
    /// The machine the attempt was assigned to.
    pub machine: MachineId,
    /// The demand reserved for this attempt at assignment.
    pub demand: Demand,
}

/// An open quarantine on a machine, opened by a failed attempt cleanup and closed only by an
/// operator event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quarantine {
    /// The quarantined machine.
    pub machine: MachineId,
    /// The attempt whose cleanup failed.
    pub attempt: AttemptId,
    /// The demand held charged on the machine while this quarantine is open.
    pub demand: Demand,
    /// Why cleanup failed.
    pub reason: String,
    /// When the quarantine was opened.
    pub opened_at: Timestamp,
}

/// Capacity counted against a machine when `place` decides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Claim {
    /// A reservation for an attempt.
    Reservation(Reservation),
    /// An aged job's hold on its best machine. It lasts for one placement round and holds only
    /// the job's own demand.
    Hold {
        /// The aged job.
        job: JobId,
        /// Its demand.
        demand: Demand,
    },
}

impl Claim {
    /// What the claim holds.
    #[must_use]
    pub fn demand(&self) -> Demand {
        match self {
            Claim::Reservation(reservation) => reservation.demand,
            Claim::Hold { demand, .. } => *demand,
        }
    }

    /// Whether the claim's disk is not yet written, so free disk does not show it yet.
    #[must_use]
    pub fn disk_unwritten(&self) -> bool {
        match self {
            Claim::Reservation(Reservation {
                phase: ReservationPhase::Pending { .. },
                ..
            })
            | Claim::Hold { .. } => true,
            Claim::Reservation(Reservation {
                phase: ReservationPhase::Live,
                ..
            }) => false,
        }
    }
}
