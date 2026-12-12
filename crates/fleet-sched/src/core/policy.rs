//! Every tunable value of the scheduler, in one place.

use serde::{Deserialize, Serialize};

use super::units::{DurationMs, Interval, Permille, Timestamp};

/// Every tunable value of the scheduler. The logic holds no other such number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    /// An observation this old or older is stale. A machine with no fresher one gets no new work.
    pub stale_after: DurationMs,
    /// How long a started attempt's lease lasts. Each heartbeat renews it for this long.
    pub lease: DurationMs,
    /// After an `Idempotent` attempt's lease runs out, the job waits this much longer before it
    /// is queued again, so the worker can stop the attempt first.
    pub requeue_margin: DurationMs,
    /// An assigned attempt must start within this time. After it, the reservation is dropped and
    /// the job is queued again. The time covers source transfer and checkout.
    pub start_within: DurationMs,
    /// A waiting job gains one priority step for each interval it waits.
    pub aging_interval: Interval,
    /// A job that has waited this long holds its own demand on its best machine.
    pub hold_after: DurationMs,
    /// Machines whose estimate is within this fraction of the best estimate count as equally
    /// fast. The design uses 20 percent.
    pub near_best: Permille,
}

impl Policy {
    /// Whether a job queued since `since` has aged past the hold limit at `now`.
    #[must_use]
    pub fn is_aged(&self, since: Timestamp, now: Timestamp) -> bool {
        now.since(since) >= self.hold_after
    }

    /// The priority steps a job queued since `since` has gained by `now`.
    #[must_use]
    pub fn aging_steps(&self, since: Timestamp, now: Timestamp) -> u64 {
        now.since(since).0 / self.aging_interval.0.get()
    }
}
