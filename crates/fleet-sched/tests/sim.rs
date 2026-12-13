//! Replay the same arrivals with and without admission.
use std::collections::BTreeSet;

use fleet_sched::core::{DurationMs, IdempotencyKey, Timestamp};
use fleet_sched::sim::{Setup, Trace, replay};
use proptest::prelude::*;

fn fixture() -> (Setup, Trace) {
    (
        toml::from_str(include_str!("fixtures/machines.toml")).expect("machine table"),
        serde_json::from_str(include_str!("fixtures/trace.json")).expect("job trace"),
    )
}

#[test]
fn contention_and_release() {
    let (setup, trace) = fixture();
    let result = replay(&setup, &trace).expect("feasible trace");
    // Six cores of work on three cores doubles the twelve seconds on oak.
    assert_eq!(result.as_happened.elapsed, DurationMs(24000));
    assert_eq!(result.as_happened.machines[&"oak".into()].cpu.over_minutes, 0.4);
    // Elm frees up at 2 s and runs two jobs in sequence at twice the reference speed.
    assert_eq!(result.fleet.elapsed, DurationMs(14000));
    assert_eq!(result.fleet.wait.median, 2000.0);
    assert_eq!(result.fleet.wait.longest, DurationMs(8000));
    assert_eq!(result.fleet.moved, 2);
    assert_eq!(result.fleet.machines[&"elm".into()].cpu.mean, 30000.0 / 14.0);
}

#[test]
fn a_job_can_outgrow_its_reservation() {
    let (setup, mut trace) = fixture();
    trace.jobs.truncate(1);
    trace.jobs[0].actual.cpu.0 = 4500;
    let result = replay(&setup, &trace).expect("the reservation fits").fleet;
    assert_eq!(result.machines[&"oak".into()].cpu.peak, 4500);
    assert_eq!(result.elapsed, DurationMs(18_000));
}

proptest! {
    #[test]
    fn feasible_jobs_finish_once_within_the_unprotected_budget(
        arrivals in prop::collection::vec((0u64..15_000, 1u64..20_000, 1u64..=2000, 1u64..=1536, any::<bool>()), 1..20)
    ) {
        let (setup, mut trace) = fixture();
        trace.outside.clear();
        let template = &trace.jobs[0];
        trace.jobs = arrivals.into_iter().enumerate().map(|(i, (at, duration, cpu, memory, second))| {
            let mut job = template.clone();
            job.id = IdempotencyKey(i.to_string());
            job.at = Timestamp(at);
            job.origin = if second { "elm" } else { "oak" }.into();
            job.duration = DurationMs(duration);
            job.actual.cpu.0 = cpu;
            job.actual.memory.0 = memory;
            job.reserve = Some(job.actual);
            job
        }).collect();
        let result = replay(&setup, &trace).expect("every request fits on either machine").fleet;
        for machine in &setup.machines {
            let stats = &result.machines[&machine.spec.id];
            prop_assert!(stats.cpu.peak <= (machine.spec.cores-machine.spec.protected.cpu).0);
            prop_assert!(stats.memory.peak <= (machine.memory-machine.spec.protected.memory).0);
        }
        prop_assert_eq!(result.jobs.len(), trace.jobs.len());
        prop_assert_eq!(result.jobs.iter().map(|job| &job.id).collect::<BTreeSet<_>>(),
                        trace.jobs.iter().map(|job| &job.id).collect::<BTreeSet<_>>());
        prop_assert!(result.jobs.iter().all(|job| job.end > job.start && job.start >= job.at));
    }
}
