//! Invariants 1, 4, 5, 6, 7, 8 and 10 on `Scheduler::apply`, over generated event sequences.

use fleet_sched::core::{
    ClassName, ClassSpec, ClassTable, Config, Demand, DurationMs, Effect, Event, ExitStatus, Interval, JobId, JobState,
    MachineId, Mib, MilliCores, Os, Policy, Priority, RetryClass, Scheduler, Scope, Timestamp,
};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use crate::check;
use crate::fixture;
use crate::generate::{EPOCH, config, job_spec};
use crate::run::{Ran, plan, run, world};

proptest! {
    #![proptest_config(config(300))]

    /// Any generated run keeps every invariant at every step and over the whole run.
    #[test]
    fn every_run_keeps_the_invariants((world, steps) in plan()) {
        let (scheduler, trace) = run(&world, &steps, |before, ran, after| {
            check::no_overcommit(&after.view())?;
            check::old_result_changes_nothing(before, ran, after)?;
            check::settled_on_report(ran, after)?;
            check::unfinished_attempt_runs_again(before, ran, after)?;
            if ran.event == Event::Tick {
                check::progress(after, ran.now)?;
            }
            Ok(())
        })
        .map_err(TestCaseError::fail)?;
        check::one_result_per_job(&trace).map_err(TestCaseError::fail)?;
        check::at_most_once_never_repeats(&trace, |job| scheduler.job(job).map(|record| record.spec.retry))
            .map_err(TestCaseError::fail)?;
        check::no_job_lost(&trace, &scheduler).map_err(TestCaseError::fail)?;
        check::replays_to(&world.config, &trace, &scheduler).map_err(TestCaseError::fail)?;
        check::kept_decisions(&scheduler).map_err(TestCaseError::fail)?;
    }

    /// Invariants 1 and 4 when many submits arrive before any observation changes: every machine
    /// reports once, then the jobs arrive and several ticks place them.
    #[test]
    fn a_burst_of_submits_never_overcommits(
        world in world(),
        jobs in proptest::collection::vec(job_spec(), 1..24),
    ) {
        let mut scheduler = Scheduler::new(world.config.clone());
        for (index, readings) in world.readings.iter().enumerate() {
            scheduler.apply(EPOCH, Event::Observe(MachineId(format!("m{index}")), readings[0].clone()));
        }
        for spec in jobs {
            scheduler.apply(EPOCH, Event::Submit(spec));
        }
        for tick in 0..3 {
            let now = Timestamp(EPOCH.0 + tick);
            scheduler.apply(now, Event::Tick);
            check::no_overcommit(&scheduler.view()).map_err(TestCaseError::fail)?;
            check::progress(&scheduler, now).map_err(TestCaseError::fail)?;
        }
    }

    /// Invariant 8, liveness: a big job behind a steady stream of higher-priority small jobs on
    /// one machine starts within a bounded time, and every job finishes once the stream stops.
    #[test]
    fn no_job_waits_forever(
        aging in 1_000u64..3_000,
        hold in 0u64..10_000,
        small_cpu in 1_000u64..=1_700,
        run_rounds in 2u64..=4,
    ) {
        let policy = Policy {
            aging_interval: Interval(NonZeroU64::new(aging).expect("the range starts at 1000")),
            hold_after: DurationMs(hold),
            ..fixture::policy()
        };
        let (scheduler, trace) = stream(policy, small_cpu, run_rounds);
        check::served_by(&trace, BIG, Timestamp(EPOCH.0 + 40 * ROUND)).map_err(TestCaseError::fail)?;
        for record in scheduler.jobs() {
            prop_assert!(matches!(record.state, JobState::Succeeded { .. }), "job {} ended {:?}", record.id, record.state);
        }
    }
}

pub const ROUND: u64 = 1_000;
pub const BIG: JobId = JobId(1);

/// One machine with 7 free cores. A job that needs all 7 is submitted first at priority 0. Then
/// for 60 rounds a small job at priority 3 arrives every other round and runs for `run_rounds`.
/// A small job holds its reservation for at least 3 rounds, so some small job always holds part of
/// the machine, while the small jobs alone stay under its capacity. Then 30 rounds pass with no
/// new jobs.
pub fn stream(policy: Policy, small_cpu: u64, run_rounds: u64) -> (Scheduler, Vec<Ran>) {
    let class = |cpu: u64| ClassSpec {
        demand: Demand {
            cpu: MilliCores(cpu),
            memory: Mib(512),
            disk: Mib(0),
        },
        ..fixture::class(Scope::Any, cpu)
    };
    let machine = fixture::machine("m0", Os::Linux, &[]);
    let config = Config {
        policy,
        classes: ClassTable(
            [
                (ClassName::from("big"), class(7_000)),
                (ClassName::from("small"), class(small_cpu)),
            ]
            .into_iter()
            .collect(),
        ),
        machines: [(machine.id.clone(), machine)].into_iter().collect(),
        hosts: BTreeMap::new(),
    };
    let mut scheduler = Scheduler::new(config);
    let mut trace = Vec::new();
    let mut apply = |scheduler: &mut Scheduler, now: Timestamp, event: Event| {
        let effects = scheduler.apply(now, event.clone());
        trace.push(Ran {
            now,
            event,
            effects: effects.clone(),
        });
        effects
    };
    let mut running = BTreeMap::new();
    for round in 0..90 {
        let now = Timestamp(EPOCH.0 + round * ROUND);
        if round == 0 {
            apply(
                &mut scheduler,
                now,
                Event::Submit(fixture::spec("big", "big", RetryClass::Idempotent)),
            );
        }
        if round < 60 && round % 2 == 0 {
            let spec = fleet_sched::core::JobSpec {
                priority: Priority(3),
                ..fixture::spec(&format!("small-{round}"), "small", RetryClass::Idempotent)
            };
            apply(&mut scheduler, now, Event::Submit(spec));
        }
        for effect in apply(&mut scheduler, now, Event::Tick) {
            if let Effect::Assign { attempt, .. } = effect {
                apply(&mut scheduler, now, Event::Started(attempt));
                running.insert(attempt, round);
            }
        }
        let done: Vec<_> = running
            .iter()
            .filter(|(_, started)| **started + run_rounds <= round)
            .map(|(attempt, _)| *attempt)
            .collect();
        for attempt in done {
            running.remove(&attempt);
            apply(
                &mut scheduler,
                now,
                Event::Finished {
                    attempt,
                    exit: ExitStatus::Code(0),
                },
            );
        }
        let live: BTreeSet<_> = running.keys().copied().collect();
        apply(
            &mut scheduler,
            now,
            Event::Observe(
                MachineId::from("m0"),
                fleet_sched::core::Observation {
                    live,
                    ..fixture::idle()
                },
            ),
        );
    }
    (scheduler, trace)
}
