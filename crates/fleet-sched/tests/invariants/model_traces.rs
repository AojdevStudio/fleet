//! The counterexamples of `FleetQuarantine.tla`, replayed on the scheduler.
//!
//! Each planted-bug config of the model has a shortest trace to its property. Each test here takes
//! the steps of one, in the comment, and the scheduler must keep the property that the bug broke.
//! `trace_blind_stop`, whose bug is in the worker, is in `tests/quarantine/worker.rs`.

use fleet_sched::core::{
    AttemptId, CleanupOutcome, Config, Effect, Event, ExitStatus, Fence, JobId, JobSpec, MachineId, Os, PlacementMode,
    Refusal, RetryClass, Scheduler, SpeedFactor, Timestamp, TrustClass,
};
use std::num::NonZeroU32;

use crate::check;
use crate::fixture;
use crate::generate::EPOCH;
use crate::run::Ran;

/// The model's fleet: m1 is trusted, m2 is disposable, and m3 is trusted and manual. The machine
/// that a bug would choose is always the fastest one.
fn fleet(speeds: [(&str, u32); 3]) -> Config {
    let mut config = fixture::config();
    config.machines = speeds
        .into_iter()
        .map(|(id, speed)| {
            let mut machine = fixture::machine(id, Os::Linux, &[]);
            machine.speed = SpeedFactor(NonZeroU32::new(speed).expect("not zero"));
            if id == "m2" {
                machine.trust = TrustClass::Disposable;
            }
            if id == "m3" {
                machine.placement = PlacementMode::Manual;
            }
            (machine.id.clone(), machine)
        })
        .collect();
    config
}

fn trusted_first() -> Config {
    fleet([("m1", 9_000), ("m2", 1_000), ("m3", 1_000)])
}

/// The scheduler, and the rule that says which quarantines must be open after each event.
struct Replay {
    scheduler: Scheduler,
    rule: check::Quarantines,
    log: Vec<(Timestamp, Event)>,
    now: Timestamp,
}

impl Replay {
    /// Every machine has reported, and the job waits.
    fn new(config: Config, job: JobSpec) -> Replay {
        let machines: Vec<MachineId> = config.machines.keys().cloned().collect();
        let mut replay = Replay {
            rule: check::Quarantines::new(&config),
            scheduler: Scheduler::new(config.clone()),
            log: Vec::new(),
            now: EPOCH,
        };
        replay.step(Event::Configured(Box::new(config)));
        for machine in machines {
            replay.step(Event::Observe(machine, fixture::idle()));
        }
        replay.step(Event::Submit(job));
        replay
    }

    /// Applies one event, and checks every property of the model that a state can show.
    fn step(&mut self, event: Event) -> Vec<Effect> {
        let before = self.scheduler.clone();
        let effects = self.scheduler.apply(self.now, event.clone());
        self.log.push((self.now, event.clone()));
        let ran = Ran {
            now: self.now,
            event,
            effects: effects.clone(),
        };
        self.rule.follow(&before, &ran, &self.scheduler).expect("B4 and B5");
        check::no_abandoned_reservations(&self.scheduler).expect("NothingAbandoned");
        check::settled_on_report(&ran, &self.scheduler).expect("SettledIsReleased");
        check::an_assigned_job_holds_its_reservation(&self.scheduler).expect("AssignedHasReservation");
        check::an_assigned_job_is_still_permitted(&self.scheduler).expect("StartsWherePermitted");
        effects
    }

    /// `Assign`: the machine a tick gives the job, if any.
    fn assign(&mut self) -> Option<MachineId> {
        let effects = self.step(Event::Tick);
        effects.into_iter().find_map(|effect| match effect {
            Effect::Assign { machine, .. } => Some(machine),
            _ => None,
        })
    }

    /// `Finish` with something left, by the first attempt.
    fn finish_dirty(&mut self, exit: ExitStatus) {
        self.step(Event::Finished {
            attempt: FIRST,
            machine: m1(),
            exit,
            cleanup: CleanupOutcome::Failed {
                reason: "the folder is locked".to_owned(),
            },
        });
        assert!(self.scheduler.is_attempt_quarantined(&m1(), FIRST), "EveryFailureOpens");
        self.assert_charged();
    }

    /// `QuarantineHoldsCharge`, against the demand of the fixture's class `build`.
    fn assert_charged(&self) {
        let held = self.scheduler.reservations().find(|held| held.attempt == FIRST);
        let held = held.expect("QuarantineHoldsCharge");
        assert_eq!((&held.machine, held.demand.cpu.0), (&m1(), 2_000));
    }
}

const FIRST: AttemptId = AttemptId {
    job: JobId(1),
    fence: Fence(1),
};

fn m1() -> MachineId {
    MachineId::from("m1")
}

/// j1 of the model, which needs a trusted machine.
fn j1() -> JobSpec {
    fixture::spec("j1", "build", RetryClass::Idempotent)
}

/// `Assign(j1, m1)`, then `Finish` with something left before the start.
fn quarantined() -> Replay {
    let mut replay = Replay::new(trusted_first(), j1());
    assert_eq!(replay.assign(), Some(m1()));
    replay.finish_dirty(ExitStatus::NotStarted);
    replay
}

/// `Assign(j1, m1)`, then `Expire(j1)`. The tick that gives the attempt up places its retry.
fn expired() -> Replay {
    let mut replay = Replay::new(trusted_first(), j1());
    assert_eq!(replay.assign(), Some(m1()));
    replay.now = replay.now + fixture::policy().start_within;
    replay.step(Event::Tick);
    assert!(!replay.scheduler.reservations().any(|held| held.attempt == FIRST));
    replay
}

/// `FleetQuarantineNeedsReservation.cfg`: assign, expire, finish with something left.
#[test]
fn trace_needs_reservation() {
    let mut replay = expired();
    replay.finish_dirty(ExitStatus::NotStarted);
}

/// `FleetQuarantineNoCharge.cfg`: assign, expire, finish with something left. The attempt had no
/// reservation any more, and the quarantine charges it again beside the retry.
#[test]
fn trace_no_charge() {
    let mut replay = expired();
    replay.finish_dirty(ExitStatus::NotStarted);
    assert_eq!(replay.scheduler.view().machines[&m1()].claimed().cpu.0, 4_000);
}

/// `FleetQuarantineReportClears.cfg`: assign, start, finish with something left, omit.
#[test]
fn trace_report_clears() {
    let mut replay = Replay::new(trusted_first(), j1());
    assert_eq!(replay.assign(), Some(m1()));
    replay.step(Event::Started(FIRST));
    replay.finish_dirty(ExitStatus::Code(0));
    replay.step(Event::Observe(m1(), fixture::idle()));
    replay.assert_charged();
}

/// `FleetQuarantineReplayMoves.cfg`: assign, finish with something left, restart without m1. The
/// new service reads the log with a configuration that has no m1.
#[test]
fn trace_replay_moves() {
    let replay = quarantined();
    let mut now = trusted_first();
    now.machines.remove(&m1());
    let mut restarted = Scheduler::new(now.clone());
    let restart = [Event::Configured(Box::new(now)), Event::Restarted];
    let restart = restart.into_iter().map(|event| (replay.now, event));
    for (at, event) in replay.log.iter().cloned().chain(restart) {
        restarted.apply(at, event);
    }
    assert!(!restarted.config().machines.contains_key(&m1()));
    let kept: Vec<_> = replay.scheduler.quarantines().collect();
    assert_eq!(restarted.quarantines().collect::<Vec<_>>(), kept);
    let charged: Vec<_> = replay.scheduler.reservations().map(|held| &held.machine).collect();
    assert_eq!(
        restarted.reservations().map(|held| &held.machine).collect::<Vec<_>>(),
        charged
    );
}

/// `FleetQuarantineForgetClears.cfg`: assign, finish with something left, forget m1.
#[test]
fn trace_forget_clears() {
    let mut replay = quarantined();
    replay.step(Event::Forget(m1()));
    replay.assert_charged();
}

/// `FleetQuarantinePlaceQuarantined.cfg`: assign, finish with something left, assign again.
#[test]
fn trace_place_quarantined() {
    let mut replay = quarantined();
    assert_eq!(replay.assign(), None, "NoAssignToQuarantined");
    replay.step(Event::ClearQuarantine {
        machine: m1(),
        attempt: FIRST,
        operator: "ops".into(),
    });
    assert_eq!(replay.assign(), Some(m1()), "the clear gives the machine back");
}

/// `FleetQuarantineIgnoreTrust.cfg`: assign j2, which needs a disposable machine, to m1.
#[test]
fn trace_ignore_trust() {
    let j2 = JobSpec {
        trust: TrustClass::Disposable,
        ..j1()
    };
    let mut replay = Replay::new(trusted_first(), j2);
    assert_eq!(replay.assign(), Some(MachineId::from("m2")), "TrustMatches");
}

/// `FleetQuarantineChooseManual.cfg`: assign j1 to m3.
#[test]
fn trace_choose_manual() {
    let manual_first = fleet([("m1", 1_000), ("m2", 1_000), ("m3", 9_000)]);
    let mut replay = Replay::new(manual_first, j1());
    assert_eq!(replay.assign(), Some(m1()), "ManualNeverChosen");
}

/// `FleetQuarantineKeepsForbidden.cfg`: assign, restart with a disposable m1, start. The same with a
/// manual m1, and with none.
#[test]
fn trace_keeps_forbidden() {
    let edits: [fn(&mut Config); 3] = [
        |now| now.machines.get_mut(&m1()).expect("in the fleet").trust = TrustClass::Disposable,
        |now| now.machines.get_mut(&m1()).expect("in the fleet").placement = PlacementMode::Manual,
        |now| assert!(now.machines.remove(&m1()).is_some()),
    ];
    for edit in edits {
        let mut replay = Replay::new(trusted_first(), j1());
        assert_eq!(replay.assign(), Some(m1()));
        let mut now = trusted_first();
        edit(&mut now);
        replay.step(Event::Configured(Box::new(now)));
        replay.step(Event::Restarted);
        assert_eq!(replay.scheduler.reservations().count(), 0);
        let refused = Effect::Refused {
            attempt: FIRST,
            refusal: Refusal::NotCurrent,
        };
        assert_eq!(replay.step(Event::Started(FIRST)), [refused], "StartsWherePermitted");
    }
}

/// `FleetQuarantineObserveKeeps.cfg`: assign, start, omit.
#[test]
fn trace_observe_keeps() {
    let mut replay = Replay::new(trusted_first(), j1());
    assert_eq!(replay.assign(), Some(m1()));
    replay.step(Event::Started(FIRST));
    assert_eq!(replay.scheduler.reservations().count(), 1);
    replay.step(Event::Observe(m1(), fixture::idle()));
    assert_eq!(replay.scheduler.reservations().count(), 0, "SettledIsReleased");
}

/// `FleetQuarantineCancelAbandons.cfg`: assign, cancel.
#[test]
fn trace_cancel_abandons() {
    let mut replay = Replay::new(trusted_first(), j1());
    assert_eq!(replay.assign(), Some(m1()));
    replay.step(Event::Cancel(JobId(1)));
    assert_eq!(replay.scheduler.reservations().count(), 0, "NothingAbandoned");
}

/// Not in the model, whose workers keep to the protocol. A worker says that a command ran before
/// its start was accepted. A clear leaves the job its reservation, which its start then counts on.
#[test]
fn a_clear_leaves_an_assigned_job_its_reservation() {
    let mut replay = Replay::new(trusted_first(), j1());
    assert_eq!(replay.assign(), Some(m1()));
    replay.finish_dirty(ExitStatus::Code(0));
    replay.step(Event::ClearQuarantine {
        machine: m1(),
        attempt: FIRST,
        operator: "ops".into(),
    });
    replay.assert_charged();
    let answer = replay.step(Event::Started(FIRST));
    assert!(
        matches!(answer.as_slice(), [Effect::StartAccepted { .. }]),
        "{answer:?}"
    );
}

/// The same report. The machine is held, and the job still gets its retry elsewhere.
#[test]
fn a_report_that_breaks_the_protocol_holds_the_machine_and_not_the_job() {
    let mut config = trusted_first();
    let mut spare = fixture::machine("m4", Os::Linux, &[]);
    spare.speed = SpeedFactor(NonZeroU32::new(1_000).expect("not zero"));
    config.machines.insert(spare.id.clone(), spare);
    let mut replay = Replay::new(config, j1());
    assert_eq!(replay.assign(), Some(m1()));
    replay.finish_dirty(ExitStatus::Code(0));
    replay.now = replay.now + fixture::policy().start_within;
    assert_eq!(replay.assign(), Some(MachineId::from("m4")));
    replay.assert_charged();
}
