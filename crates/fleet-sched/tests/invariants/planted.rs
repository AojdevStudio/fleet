//! Each checker must catch a planted bug. Each test plants one bug in a decision, a view or a
//! run, without any switch in the library, and asserts the checker fails. A checker that passes
//! here proves nothing elsewhere.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use fleet_sched::core::{
    AttemptId, Claim, ClassName, CleanupOutcome, Demand, DurationMs, Effect, Event, ExitStatus, Fence, FleetView,
    Interval, JobId, JobRequest, MachineId, MachineView, Mib, MilliCores, Os, Outcome, PlacementMode, Policy,
    Principal, Quarantine, Reservation, ReservationPhase, RetryClass, Scheduler, Scope, Stamped, Timestamp, TrustClass,
    place,
};

use crate::check;
use crate::fixture::{classes, config, idle, machine, policy, spec};
use crate::generate::EPOCH;
use crate::run::Ran;
use crate::scheduler_props::{BIG, ROUND, cpu_bound, stream};

fn request(id: u64, class_name: &str) -> JobRequest {
    let table = classes();
    let class = table
        .get(&ClassName::from(class_name))
        .expect("the fixture has this class")
        .clone();
    JobRequest {
        id: JobId(id),
        spec: spec(&format!("k{id}"), class_name, RetryClass::Idempotent),
        class,
    }
}

/// A Mac and a Linux machine, both observed at `EPOCH`, and a Windows machine last seen long ago.
fn fleet() -> FleetView {
    let machines = [
        (machine("linux", Os::Linux, &[]), Some(EPOCH)),
        (machine("mac", Os::Macos, &["xcode"]), Some(EPOCH)),
        (machine("old", Os::Windows, &[]), Some(Timestamp(EPOCH.0 - 120_000))),
    ];
    FleetView {
        policy: policy(),
        machines: machines
            .into_iter()
            .map(|(spec, seen)| {
                let observation = seen.map(|at| Stamped { at, value: idle() });
                (
                    spec.id.clone(),
                    MachineView {
                        spec,
                        observation,
                        claims: Vec::new(),
                        quarantines: Vec::new(),
                    },
                )
            })
            .collect(),
        hosts: BTreeMap::new(),
    }
}

#[test]
fn a_portable_build_goes_to_the_machine_with_fewer_unneeded_capabilities() {
    let decision = place(&request(1, "build"), &fleet(), EPOCH);
    assert_eq!(decision.choice, Some(MachineId::from("linux")));
    check::decision(&decision).expect("the real decision keeps every rule");
}

#[test]
fn invariant_2_catches_a_decision_that_picked_a_stale_machine() {
    let mut decision = place(&request(1, "build"), &fleet(), EPOCH);
    decision.choice = Some(MachineId::from("old"));
    assert!(check::chosen_is_fresh(&decision).is_err());
}

#[test]
fn invariant_2_catches_a_decision_that_picked_a_machine_never_observed() {
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("linux"))
        .expect("in the fleet")
        .observation = None;
    let mut decision = place(&request(1, "build"), &view, EPOCH);
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_is_fresh(&decision).is_err());
}

#[test]
fn invariant_3_catches_a_decision_that_picked_an_incompatible_machine() {
    let mut decision = place(&request(1, "mac"), &fleet(), EPOCH);
    assert_eq!(decision.choice, Some(MachineId::from("mac")));
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_is_compatible_and_permitted(&decision).is_err());
}

#[test]
fn invariant_3_catches_a_decision_that_picked_a_machine_set_aside_for_a_project() {
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("linux"))
        .expect("in the fleet")
        .spec
        .allowed
        .projects = Scope::Only(BTreeSet::new());
    let mut decision = place(&request(1, "build"), &view, EPOCH);
    assert_eq!(decision.choice, Some(MachineId::from("mac")));
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_is_compatible_and_permitted(&decision).is_err());
}

#[test]
fn invariant_1_catches_placement_that_forgets_the_ledger() {
    // A scheduler that forgets its ledger places every job against the empty view. The real
    // `place` then fills the Linux machine past its 8 cores, and the checker must say so.
    let empty = fleet();
    let mut ledger = fleet();
    for id in 1..=4 {
        let decision = place(&request(id, "build"), &empty, EPOCH);
        let chosen = decision.choice.expect("the empty fleet has room");
        ledger
            .machines
            .get_mut(&chosen)
            .expect("in the fleet")
            .claims
            .push(Claim::Reservation(Reservation {
                attempt: AttemptId {
                    job: JobId(id),
                    fence: Fence(1),
                },
                machine: chosen,
                demand: request(id, "build").demand(),
                phase: ReservationPhase::Pending { until: EPOCH },
            }));
    }
    assert!(check::no_overcommit(&ledger, &BTreeSet::new()).is_err());
}

#[test]
fn invariant_1_catches_a_decision_that_chose_a_full_machine() {
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("linux"))
        .expect("in the fleet")
        .claims
        .push(Claim::Hold {
            job: JobId(9),
            demand: Demand {
                cpu: MilliCores(6_000),
                memory: Mib(0),
                disk: Mib(0),
            },
        });
    let mut decision = place(&request(1, "build"), &view, EPOCH);
    assert_ne!(decision.choice, Some(MachineId::from("linux")));
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_has_room(&decision).is_err());
}

#[test]
fn invariant_10_catches_a_decision_whose_choice_was_edited() {
    let mut decision = place(&request(1, "build"), &fleet(), EPOCH);
    decision.choice = Some(MachineId::from("mac"));
    assert!(check::replays(&decision).is_err());
}

#[test]
fn invariant_10_catches_a_decision_whose_inputs_were_edited() {
    let mut decision = place(&request(1, "build"), &fleet(), EPOCH);
    decision.inputs.now = Timestamp(EPOCH.0 + 1_000_000);
    assert!(check::replays(&decision).is_err());
}

#[test]
fn invariant_4_catches_a_ledger_that_ignores_the_protected_share() {
    // 8 cores with 1 protected: a claim of 7.001 cores uses part of the protected core.
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("linux"))
        .expect("in the fleet")
        .claims
        .push(Claim::Hold {
            job: JobId(1),
            demand: Demand {
                cpu: MilliCores(7_001),
                memory: Mib(0),
                disk: Mib(0),
            },
        });
    assert!(check::no_overcommit(&view, &BTreeSet::new()).is_err());
}

/// Applies events to a scheduler and records them.
fn drive(scheduler: &mut Scheduler, events: impl IntoIterator<Item = (u64, Event)>) -> Vec<Ran> {
    events
        .into_iter()
        .map(|(offset, event)| {
            let now = Timestamp(EPOCH.0 + offset);
            let effects = scheduler.apply(now, event.clone());
            Ran { now, event, effects }
        })
        .collect()
}

fn observe_linux(offset: u64) -> (u64, Event) {
    (offset, Event::Observe(MachineId::from("linux"), idle()))
}

fn attempt(job: u64, fence: u64) -> AttemptId {
    AttemptId {
        job: JobId(job),
        fence: Fence(fence),
    }
}

/// Job 1 (`build`) started on the Linux machine as attempt 1.1.
fn running(retry: RetryClass) -> (Scheduler, Vec<Ran>) {
    let mut scheduler = Scheduler::new(config());
    let trace = drive(
        &mut scheduler,
        [
            observe_linux(0),
            (0, Event::Submit(spec("k1", "build", retry))),
            (0, Event::Tick),
            (0, Event::Started(attempt(1, 1))),
        ],
    );
    assert_eq!(scheduler.job(JobId(1)).map(|record| record.last_fence), Some(Fence(1)));
    (scheduler, trace)
}

#[test]
fn invariant_5_catches_a_replay_that_drops_an_event() {
    let mut scheduler = Scheduler::new(config());
    let trace = drive(
        &mut scheduler,
        [
            observe_linux(0),
            (0, Event::Submit(spec("k1", "build", RetryClass::Idempotent))),
            (0, Event::Tick),
        ],
    );
    check::replays_to(&config(), &trace, &scheduler).expect("the full log replays");
    assert!(check::replays_to(&config(), &trace[1..], &scheduler).is_err());
}

#[test]
fn invariant_5_catches_a_scheduler_that_lost_its_jobs() {
    let (_, trace) = running(RetryClass::Idempotent);
    assert!(check::no_job_lost(&trace, &Scheduler::new(config())).is_err());
}

#[test]
fn invariant_6_catches_two_accepted_results_for_one_job() {
    let accepted = |fence| Ran {
        now: EPOCH,
        event: Event::Tick,
        effects: vec![Effect::ResultAccepted {
            attempt: attempt(1, fence),
            outcome: Outcome::Succeeded,
        }],
    };
    assert!(check::one_result_per_job(&[accepted(1), accepted(2)]).is_err());
}

#[test]
fn invariant_6_catches_an_old_result_that_changed_the_job() {
    // Attempt 1.1 lost its lease and the job moved on to attempt 1.2. A scheduler that accepts
    // the late result of 1.1 ends with the job settled.
    let (mut before, _) = running(RetryClass::Idempotent);
    let lapse = policy().lease.0 + policy().requeue_margin.0;
    drive(&mut before, [observe_linux(lapse), (lapse, Event::Tick)]);
    assert_eq!(before.job(JobId(1)).map(|record| record.last_fence), Some(Fence(2)));
    let late = Event::Finished {
        attempt: attempt(1, 1),
        machine: MachineId::from("linux"),
        exit: ExitStatus::Code(0),
        cleanup: CleanupOutcome::Clean,
    };
    let mut after = before.clone();
    let ran = Ran {
        now: EPOCH,
        event: late.clone(),
        effects: after.apply(EPOCH, late),
    };
    check::old_result_changes_nothing(&before, &ran, &after).expect("the real scheduler refuses it");
    after.apply(EPOCH, Event::Started(attempt(1, 2)));
    after.apply(
        EPOCH,
        Event::Finished {
            attempt: attempt(1, 2),
            machine: MachineId::from("linux"),
            exit: ExitStatus::Code(0),
            cleanup: CleanupOutcome::Clean,
        },
    );
    assert!(check::old_result_changes_nothing(&before, &ran, &after).is_err());
}

#[test]
fn the_failure_table_catches_a_lease_stop_taken_for_the_result() {
    // The worker stopped attempt 1.1 because its lease ran out. A scheduler that takes how the
    // command ended for the job's result fails the job with the worker's signal.
    let (before, _) = running(RetryClass::Idempotent);
    let stopped = Event::Finished {
        attempt: attempt(1, 1),
        machine: MachineId::from("linux"),
        exit: ExitStatus::LeaseLost,
        cleanup: CleanupOutcome::Clean,
    };
    let mut after = before.clone();
    let ran = Ran {
        now: EPOCH,
        event: stopped.clone(),
        effects: after.apply(EPOCH, stopped),
    };
    check::unfinished_attempt_runs_again(&before, &ran, &after).expect("the real scheduler queues it again");
    let mut buggy = before.clone();
    buggy.apply(
        EPOCH,
        Event::Finished {
            attempt: attempt(1, 1),
            machine: MachineId::from("linux"),
            exit: ExitStatus::Signal(15),
            cleanup: CleanupOutcome::Clean,
        },
    );
    assert!(check::unfinished_attempt_runs_again(&before, &ran, &buggy).is_err());
}

#[test]
fn stop_orders_catch_a_stop_that_no_order_lists() {
    // A cancel stops running attempt 1.1. A service that kept stop orders only in memory would
    // forget it, which is what a step whose stop no order lists looks like.
    let (mut scheduler, _) = running(RetryClass::Idempotent);
    let cancel = Event::Cancel(JobId(1));
    let ran = Ran {
        now: EPOCH,
        event: cancel.clone(),
        effects: scheduler.apply(EPOCH, cancel),
    };
    check::stops_follow_state(&ran, &scheduler).expect("the real scheduler lists the stop");
    let (still_running, _) = running(RetryClass::Idempotent);
    assert!(check::stops_follow_state(&ran, &still_running).is_err());
}

#[test]
fn invariant_6_catches_a_report_that_left_a_reservation_behind() {
    // The machine reports that attempt 1.1 is gone. A scheduler that ignores the report keeps
    // the reservation.
    let (ignored, _) = running(RetryClass::Idempotent);
    let ran = Ran {
        now: EPOCH,
        event: observe_linux(0).1,
        effects: Vec::new(),
    };
    assert!(check::settled_on_report(&ran, &ignored).is_err());
}

#[test]
fn invariant_7_catches_a_second_attempt_of_a_job_that_may_have_run() {
    let (_, mut trace) = running(RetryClass::AtMostOnce);
    trace.push(Ran {
        now: EPOCH,
        event: Event::Tick,
        effects: vec![Effect::Assign {
            attempt: attempt(1, 2),
            machine: MachineId::from("mac"),
            demand: Demand::default(),
            start_by: EPOCH,
        }],
    });
    assert!(check::at_most_once_never_repeats(&trace, |_| Some(RetryClass::AtMostOnce)).is_err());
}

#[test]
fn invariant_8_catches_a_tick_that_skipped_a_job_that_fits() {
    let mut scheduler = Scheduler::new(config());
    drive(
        &mut scheduler,
        [
            observe_linux(0),
            (0, Event::Submit(spec("k1", "build", RetryClass::Idempotent))),
        ],
    );
    assert!(check::progress(&scheduler, EPOCH).is_err());
}

#[test]
fn invariant_8_catches_starvation_when_jobs_never_age() {
    let never = Policy {
        aging_interval: Interval(NonZeroU64::new(u64::MAX).expect("not zero")),
        hold_after: DurationMs(u64::MAX),
        ..policy()
    };
    let (big, small) = cpu_bound(1_500);
    let (_, trace) = stream(never, big, small, 3);
    assert!(check::served_by(&trace, BIG, Timestamp(EPOCH.0 + 40 * ROUND)).is_err());
}

#[test]
fn b1_catches_a_decision_that_mismatches_trust_class() {
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("mac"))
        .expect("in the fleet")
        .spec
        .trust = TrustClass::Disposable;
    let mut job = request(1, "build");
    job.spec.trust = TrustClass::Disposable;
    let mut decision = place(&job, &view, EPOCH);
    assert_eq!(decision.choice, Some(MachineId::from("mac")));
    check::chosen_matches_trust(&decision).expect("real decision matches trust");
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_matches_trust(&decision).is_err());
}

#[test]
fn b2_catches_a_decision_that_picked_a_manual_only_machine() {
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("linux"))
        .expect("in the fleet")
        .spec
        .placement = PlacementMode::Manual;
    let mut decision = place(&request(1, "build"), &view, EPOCH);
    assert_eq!(decision.choice, Some(MachineId::from("mac")));
    check::chosen_is_automatic(&decision).expect("real decision skips manual machine");
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_is_automatic(&decision).is_err());
}

#[test]
fn b1_catches_a_start_where_the_new_configuration_forbids_it() {
    let mut leased = Scheduler::new(config());
    drive(
        &mut leased,
        [
            observe_linux(0),
            (0, Event::Submit(spec("k1", "build", RetryClass::Idempotent))),
            (0, Event::Tick),
        ],
    );
    let start = |scheduler: Scheduler| {
        let ran = drive(&mut scheduler.clone(), [(0, Event::Started(attempt(1, 1)))]).remove(0);
        assert!(matches!(ran.effects[..], [Effect::StartAccepted { .. }]));
        check::a_start_is_still_permitted(&scheduler, &ran)
    };
    start(leased.clone()).expect("the machine is still a trusted one");
    // A scheduler that only swaps the configuration keeps the assignment, and accepts its start.
    let mut json = serde_json::to_value(&leased).expect("the state serializes");
    json["config"]["machines"]["linux"]["trust"] = serde_json::json!("disposable");
    let buggy: Scheduler = serde_json::from_value(json).expect("the state parses");
    assert!(start(buggy).is_err());
}

#[test]
fn b4_catches_a_decision_that_picked_a_quarantined_machine() {
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("linux"))
        .expect("in the fleet")
        .quarantines
        .push(Quarantine {
            machine: MachineId::from("linux"),
            attempt: attempt(9, 1),
            reason: "worktree removal failed".to_owned(),
            opened_at: EPOCH,
        });
    let mut decision = place(&request(1, "build"), &view, EPOCH);
    assert_eq!(decision.choice, Some(MachineId::from("mac")));
    check::chosen_is_not_quarantined(&decision).expect("real decision skips quarantined machine");
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_is_not_quarantined(&decision).is_err());
}

fn failed_cleanup() -> Event {
    Event::Finished {
        attempt: attempt(1, 1),
        machine: MachineId::from("linux"),
        exit: ExitStatus::Code(0),
        cleanup: CleanupOutcome::Failed {
            reason: "could not remove folder".to_owned(),
        },
    }
}

/// Follows the run of attempt 1.1 up to its failed cleanup. Returns the rule, the state before
/// the failed cleanup, its event and the state after it.
fn quarantined() -> (check::Quarantines, Scheduler, Ran, Scheduler) {
    let (before, trace) = running(RetryClass::Idempotent);
    let mut rule = check::Quarantines::new(&config());
    for ran in &trace {
        rule.follow(&before, ran, &before).expect("nothing is quarantined yet");
    }
    let mut after = before.clone();
    let failed = drive(&mut after, [(0, failed_cleanup())]).remove(0);
    (rule, before, failed, after)
}

fn report() -> Ran {
    Ran {
        now: EPOCH,
        event: observe_linux(0).1,
        effects: Vec::new(),
    }
}

#[test]
fn b4_catches_a_failed_cleanup_that_opened_no_quarantine() {
    let (mut rule, before, failed, _) = quarantined();
    assert!(rule.follow(&before, &failed, &before).is_err());
}

#[test]
fn b4_catches_a_job_assigned_to_a_quarantined_machine() {
    let (mut rule, before, failed, after) = quarantined();
    rule.follow(&before, &failed, &after)
        .expect("the real scheduler opens it");
    let assign = Ran {
        effects: vec![Effect::Assign {
            attempt: attempt(2, 1),
            machine: MachineId::from("linux"),
            demand: Demand::default(),
            start_by: EPOCH,
        }],
        ..report()
    };
    assert!(rule.follow(&after, &assign, &after).is_err());
}

#[test]
fn b4_catches_a_quarantined_reservation_released_by_a_report() {
    let (mut rule, before, failed, mut after) = quarantined();
    rule.follow(&before, &failed, &after)
        .expect("the real scheduler opens it");
    after.apply(EPOCH, report().event);
    rule.follow(&after, &report(), &after)
        .expect("the real scheduler keeps it");
    let mut json = serde_json::to_value(&after).expect("the state serializes");
    json["reservations"] = serde_json::json!({});
    let buggy: Scheduler = serde_json::from_value(json).expect("the state parses");
    assert!(rule.follow(&after, &report(), &buggy).is_err());
}

#[test]
fn b4_catches_a_charge_that_is_not_the_demand_of_the_job() {
    // A scheduler that works out a demand of zero reserves, charges and assigns it everywhere. The
    // expected charge must not come from its own answer.
    let (scheduler, mut trace) = running(RetryClass::Idempotent);
    let follow = |trace: &[Ran]| {
        let mut rule = check::Quarantines::new(&config());
        trace
            .iter()
            .try_for_each(|ran| rule.follow(&scheduler, ran, &scheduler))
    };
    follow(&trace).expect("the real scheduler reserves what the class says");
    for effect in trace.iter_mut().flat_map(|ran| &mut ran.effects) {
        if let Effect::Assign { demand, .. } = effect {
            *demand = Demand::default();
        }
    }
    assert!(follow(&trace).is_err());
}

#[test]
fn b5_catches_a_quarantine_closed_without_an_operator() {
    let (mut rule, before, failed, after) = quarantined();
    rule.follow(&before, &failed, &after)
        .expect("the real scheduler opens it");
    let clear = Event::ClearQuarantine {
        machine: MachineId::from("linux"),
        attempt: attempt(1, 1),
        operator: Principal::from("ops-alice"),
    };
    let mut closed = after.clone();
    let cleared = drive(&mut closed, [(0, clear)]).remove(0);
    assert!(rule.follow(&after, &report(), &closed).is_err(), "a report closed it");
    rule.follow(&after, &cleared, &closed)
        .expect("an operator may close it");
}

#[test]
fn b6_catches_an_abandoned_pending_reservation_after_cancel() {
    let mut scheduler = Scheduler::new(config());
    drive(
        &mut scheduler,
        [
            observe_linux(0),
            (0, Event::Submit(spec("k1", "build", RetryClass::Idempotent))),
            (0, Event::Tick),
        ],
    );
    let mut cancelled = scheduler.clone();
    cancelled.apply(EPOCH, Event::Cancel(JobId(1)));
    check::no_abandoned_reservations(&cancelled).expect("real cancel releases pending reservation");

    // Plant a bug where the job is cancelled but the pending reservation was left behind.
    let mut buggy_json: serde_json::Value = serde_json::to_value(&scheduler).expect("serialize");
    buggy_json["jobs"]["1"]["state"] = serde_json::json!("cancelled");
    let buggy: Scheduler = serde_json::from_value(buggy_json).expect("deserialize");
    assert!(check::no_abandoned_reservations(&buggy).is_err());
}
