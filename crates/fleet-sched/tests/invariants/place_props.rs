//! Invariants 1, 2, 3 and 10 on `place`, plus the choice rule.

use fleet_sched::core::{Claim, Decision, JobId, Reservation, ReservationPhase, place};
use proptest::prelude::*;
use std::collections::BTreeSet;

use crate::check;
use crate::generate::{config, job_request, view};

proptest! {
    #![proptest_config(config(400))]

    /// Any view, any job: the decision chooses only a fresh, compatible, permitted machine with
    /// room, follows the choice rule, replays to itself and survives a JSON round trip.
    #[test]
    fn place_keeps_every_rule((view, now) in view(), job in job_request()) {
        let decision = place(&job, &view, now);
        check::decision(&decision).map_err(TestCaseError::fail)?;
        let json = serde_json::to_string(&decision).expect("a decision serializes");
        let back: Decision = serde_json::from_str(&json).expect("a decision deserializes");
        prop_assert_eq!(back, decision);
    }

    /// Several jobs placed in a row, each against the claims of the ones before it and before any
    /// observation changes, never overcommit a machine or a host.
    #[test]
    fn placements_in_a_row_never_overcommit(
        (view, now) in view(),
        jobs in proptest::collection::vec(job_request(), 1..12),
    ) {
        let mut view = view.without_fleet_work();
        for (index, mut job) in jobs.into_iter().enumerate() {
            job.id = JobId(index as u64);
            let decision = place(&job, &view, now);
            check::decision(&decision).map_err(TestCaseError::fail)?;
            if let Some(chosen) = decision.choice {
                let machine = view.machines.get_mut(&chosen).expect("the choice is in the view");
                machine.claims.push(Claim::Reservation(Reservation {
                    attempt: fleet_sched::core::AttemptId { job: job.id, fence: fleet_sched::core::Fence(1) },
                    machine: chosen,
                    demand: job.demand(),
                    phase: ReservationPhase::Pending { until: now },
                }));
            }
            check::no_overcommit(&view, &BTreeSet::new()).map_err(TestCaseError::fail)?;
        }
    }
}
