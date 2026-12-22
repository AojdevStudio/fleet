//! Invariants 1, 4, 5, 6, 7, 8 and 10 on `Scheduler::apply`, over generated event sequences.

use fleet_sched::core::{
    AttemptId, ClassName, ClassSpec, ClassTable, CleanupOutcome, Config, Demand, DurationMs, Effect, Event, ExitStatus,
    Fence, Interval, JobId, JobState, MachineId, Mib, MilliCores, Observation, Os, Policy, Principal, Priority,
    RetryClass, Scheduler, Scope, Timestamp, Usage,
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
        let mut quarantines = check::Quarantines::new(&world.config);
        let (scheduler, trace) = run(&world, &steps, |before, ran, after| {
            quarantines.follow(before, ran, after)?;
            check::no_overcommit(&after.view(), &quarantines.late)?;
            check::old_result_changes_nothing(before, ran, after)?;
            check::an_assigned_job_holds_its_reservation(after)?;
            check::an_assigned_job_is_still_permitted(after)?;
            check::no_abandoned_reservations(after)?;
            check::settled_on_report(ran, after)?;
            check::unfinished_attempt_runs_again(before, ran, after)?;
            check::stops_follow_state(ran, after)?;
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

    /// B6: after any run containing cancels, failures, and lease expiries, once workers report
    /// that stopped attempts are gone, every non-active reservation is either released or held by
    /// an open quarantine — never abandoned. Clearing all open quarantines releases the rest.
    #[test]
    fn reservations_after_cancel_failure_or_expiry_release_or_quarantine((world, steps) in plan()) {
        let (mut scheduler, _trace) = run(&world, &steps, |_, _, _| Ok(())).map_err(TestCaseError::fail)?;

        // Advance past every pending start and lease expiry, then deliver observations listing
        // only active running/needs-confirmation current attempts (all cancelled, failed, or
        // expired attempts have exited).
        let policy = scheduler.config().policy;
        let advance = policy.start_within.0 + policy.lease.0 + policy.requeue_margin.0 + 1_000;
        let drain_at = Timestamp(EPOCH.0 + steps.iter().map(|s| s.advance).sum::<u64>() + advance);
        scheduler.apply(drain_at, Event::Tick);

        let machines: Vec<MachineId> = scheduler.config().machines.keys().cloned().collect();
        for machine in &machines {
            let active_live: BTreeSet<_> = scheduler
                .jobs()
                .filter_map(|record| match &record.state {
                    JobState::Running { machine: m, fence, .. }
                    | JobState::NeedsConfirmation { machine: m, fence }
                        if m == machine =>
                    {
                        Some(fleet_sched::core::AttemptId {
                            job: record.id,
                            fence: *fence,
                        })
                    }
                    _ => None,
                })
                .collect();
            scheduler.apply(
                drain_at,
                Event::Observe(
                    machine.clone(),
                    Observation {
                        live: active_live,
                        ..fixture::idle()
                    },
                ),
            );
        }

        // Every reservation for a cancelled, failed, succeeded, or superseded attempt must be
        // backed by an open quarantine — never abandoned.
        for reservation in scheduler.reservations() {
            let active = scheduler.job(reservation.attempt.job).is_some_and(|record| {
                matches!(
                    &record.state,
                    JobState::Leased { fence, .. }
                        | JobState::Running { fence, .. }
                        | JobState::NeedsConfirmation { fence, .. }
                        if *fence == reservation.attempt.fence
                )
            });
            if !active {
                prop_assert!(
                    scheduler.is_attempt_quarantined(&reservation.machine, reservation.attempt),
                    "abandoned reservation {:?} after cancel/failure/expiry with no open quarantine",
                    reservation
                );
            }
        }

        // Once an operator clears every open quarantine, zero non-active reservations remain.
        let open: Vec<_> = scheduler
            .quarantines()
            .map(|q| (q.machine.clone(), q.attempt))
            .collect();
        for (machine, attempt) in open {
            scheduler.apply(
                drain_at,
                Event::ClearQuarantine {
                    machine,
                    attempt,
                    operator: Principal::from("ops-drain"),
                },
            );
        }
        prop_assert!(scheduler.quarantines().next().is_none());
        for reservation in scheduler.reservations() {
            let active = scheduler.job(reservation.attempt.job).is_some_and(|record| {
                matches!(
                    &record.state,
                    JobState::Leased { fence, .. }
                        | JobState::Running { fence, .. }
                        | JobState::NeedsConfirmation { fence, .. }
                        if *fence == reservation.attempt.fence
                )
            });
            prop_assert!(
                active,
                "reservation {:?} remained after all quarantines were cleared",
                reservation
            );
        }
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
            check::no_overcommit(&scheduler.view(), &BTreeSet::new()).map_err(TestCaseError::fail)?;
            check::progress(&scheduler, now).map_err(TestCaseError::fail)?;
        }
    }

    /// Invariant 8, liveness: a big job behind a steady stream of higher-priority small jobs on
    /// one machine starts within a bounded time, and every job finishes once the stream stops.
    /// The big job lacks CPU in some runs and memory in others.
    #[test]
    fn no_job_waits_forever(
        aging in 1_000u64..3_000,
        hold in 0u64..10_000,
        (big, small) in prop_oneof![(1_000u64..=1_700).prop_map(cpu_bound), Just(memory_bound())],
        run_rounds in 2u64..=4,
    ) {
        let policy = Policy {
            aging_interval: Interval(NonZeroU64::new(aging).expect("the range starts at 1000")),
            hold_after: DurationMs(hold),
            ..fixture::policy()
        };
        let (scheduler, trace) = stream(policy, big, small, run_rounds);
        check::served_by(&trace, BIG, Timestamp(EPOCH.0 + 40 * ROUND)).map_err(TestCaseError::fail)?;
        for record in scheduler.jobs() {
            prop_assert!(matches!(record.state, JobState::Succeeded { .. }), "job {} ended {:?}", record.id, record.state);
        }
    }
}

pub const ROUND: u64 = 1_000;
pub const BIG: JobId = JobId(1);

/// A big job that needs all 7 free cores of the machine, and a small job.
pub fn cpu_bound(small_cpu: u64) -> (Demand, Demand) {
    let demand = |cpu, memory| Demand {
        cpu: MilliCores(cpu),
        memory: Mib(memory),
        disk: Mib(0),
    };
    (demand(7_000, 512), demand(small_cpu, 512))
}

/// A big job that needs 12 GiB of the machine's 16 GiB, and a small job that needs 4 GiB. With 1
/// GiB protected, the big job fits only when no small job runs.
pub fn memory_bound() -> (Demand, Demand) {
    let demand = |memory| Demand {
        cpu: MilliCores(1_000),
        memory: Mib(memory),
        disk: Mib(0),
    };
    (demand(12_288), demand(4_096))
}

/// One machine with 7 free cores and 15 free GiB. The big job is submitted first at priority 0.
/// Then for 60 rounds a small job at priority 3 arrives every other round and runs for
/// `run_rounds`. A small job holds its reservation for at least 3 rounds, so some small job always
/// holds part of the machine, while the small jobs alone stay under its capacity. Then 30 rounds
/// pass with no new jobs. Each round the machine reports what the running jobs really use.
pub fn stream(policy: Policy, big: Demand, small: Demand, run_rounds: u64) -> (Scheduler, Vec<Ran>) {
    let class = |demand: Demand| ClassSpec {
        demand,
        ..fixture::class(Scope::Any, demand.cpu.0)
    };
    let machine = fixture::machine("m0", Os::Linux, &[]);
    let config = Config {
        policy,
        classes: ClassTable(
            [
                (ClassName::from("big"), class(big)),
                (ClassName::from("small"), class(small)),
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
                    machine: MachineId::from("m0"),
                    exit: ExitStatus::Code(0),
                    cleanup: CleanupOutcome::Clean,
                },
            );
        }
        let live: BTreeSet<_> = running.keys().copied().collect();
        let used = live
            .iter()
            .map(|attempt| if attempt.job == BIG { big } else { small })
            .fold(Demand::default(), |sum, demand| sum + demand);
        let idle = fixture::idle();
        apply(
            &mut scheduler,
            now,
            Event::Observe(
                MachineId::from("m0"),
                fleet_sched::core::Observation {
                    live,
                    busy: used.cpu,
                    memory_available: idle.memory_available - used.memory,
                    fleet_usage: Usage {
                        cpu: used.cpu,
                        memory: used.memory,
                    },
                    ..idle
                },
            ),
        );
    }
    (scheduler, trace)
}

const FAILED: CleanupOutcome = CleanupOutcome::Failed { reason: String::new() };

/// Job 1 fails its cleanup on the Linux machine, as attempt 1.1.
fn failed_on_linux() -> Vec<Event> {
    let attempt = AttemptId {
        job: JobId(1),
        fence: Fence(1),
    };
    let finished = Event::Finished {
        attempt,
        machine: MachineId::from("linux"),
        exit: ExitStatus::Code(0),
        cleanup: FAILED,
    };
    vec![
        Event::Observe(MachineId::from("linux"), fixture::idle()),
        Event::Observe(MachineId::from("mac"), fixture::idle()),
        Event::Submit(fixture::spec("job", "build", RetryClass::Idempotent)),
        Event::Tick,
        Event::Started(attempt),
        finished,
    ]
}

/// The open quarantines and what each machine is charged.
fn held(scheduler: &Scheduler) -> Vec<(&str, u64)> {
    let charge = |machine: &MachineId| {
        let on = scheduler.reservations().filter(|held| &held.machine == machine);
        on.map(|held| held.demand.cpu.0).sum()
    };
    let open = scheduler.quarantines();
    open.map(|open| (open.machine.0.as_str(), charge(&open.machine)))
        .collect()
}

/// `Forget` removes the machine and leaves its quarantine, with the charge, to an operator.
#[test]
fn forgetting_a_machine_keeps_its_quarantine() {
    let mut scheduler = Scheduler::new(fixture::config());
    for event in failed_on_linux() {
        scheduler.apply(EPOCH, event);
    }
    assert_eq!(held(&scheduler), [("linux", 2_000)]);
    scheduler.apply(EPOCH, Event::Forget(MachineId::from("linux")));
    assert!(!scheduler.config().machines.contains_key(&MachineId::from("linux")));
    assert_eq!(held(&scheduler), [("linux", 2_000)]);
}

/// The report names its machine, so even a replay that puts the job on another machine
/// opens the quarantine where the cleanup failed, and charges that machine only.
#[test]
fn a_replay_that_places_the_job_elsewhere_keeps_the_quarantine_where_it_was() {
    let mut config = fixture::config();
    config.machines.remove(&MachineId::from("linux"));
    let mut scheduler = Scheduler::new(config);
    for event in failed_on_linux() {
        scheduler.apply(EPOCH, event);
    }
    assert_eq!(held(&scheduler), [("linux", 2_000)]);
    assert_eq!(scheduler.reservations().count(), 1);
}

/// Found by `every_run_keeps_the_invariants`: the worker listed an attempt whose start it had not
/// asked for yet, the job was cancelled, and the cleanup failed. The clear must end the pending
/// reservation, because no later report would.
#[test]
fn a_clear_frees_an_attempt_that_was_listed_and_never_started() {
    let linux = MachineId::from("linux");
    let attempt = AttemptId {
        job: JobId(1),
        fence: Fence(1),
    };
    let mut scheduler = Scheduler::new(fixture::config());
    let listed = Observation {
        live: [attempt].into_iter().collect(),
        ..fixture::idle()
    };
    let clear = Event::ClearQuarantine {
        machine: linux.clone(),
        attempt,
        operator: Principal::from("ops"),
    };
    let failed = Event::Finished {
        attempt,
        machine: linux.clone(),
        exit: ExitStatus::NotStarted,
        cleanup: FAILED,
    };
    let before_the_start = failed_on_linux().into_iter().take(4);
    let then = [Event::Observe(linux, listed), failed, Event::Cancel(JobId(1)), clear];
    for event in before_the_start.chain(then) {
        scheduler.apply(EPOCH, event);
    }
    assert_eq!(scheduler.quarantines().count(), 0);
    assert_eq!(scheduler.reservations().count(), 0);
}
