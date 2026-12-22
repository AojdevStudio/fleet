//! Generated event sequences and the harness that drives a scheduler through them.
//!
//! A plan holds abstract actions such as "start some leased attempt". The harness turns each one
//! into a concrete `Event` against the scheduler's state at that step, applies it and records the
//! timestamped event, so a run can be replayed exactly.

use fleet_sched::core::{
    AttemptId, CleanupOutcome, Config, Effect, Event, ExitStatus, Fence, JobSpec, JobState, MachineId, Observation,
    PlacementMode, Principal, Scheduler, Timestamp, TrustClass,
};
use proptest::prelude::*;

use crate::check::Checked;
use crate::generate::{EPOCH, class_table, host_budgets, job_spec, observation, policy, rigs};

/// A fleet and a few observations each machine can report.
#[derive(Debug, Clone)]
pub struct World {
    pub config: Config,
    pub readings: Vec<Vec<Observation>>,
}

pub fn world() -> impl Strategy<Value = World> {
    (policy(), rigs(1..=4), host_budgets(), class_table()).prop_flat_map(|(policy, rigs, hosts, classes)| {
        let readings: Vec<_> = rigs
            .iter()
            .map(|rig| proptest::collection::vec(observation(rig), 1..4))
            .collect();
        let config = Config {
            policy,
            classes,
            machines: rigs.into_iter().map(|rig| (rig.spec.id.clone(), rig.spec)).collect(),
            hosts,
        };
        (Just(config), readings).prop_map(|(config, readings)| World { config, readings })
    })
}

/// One abstract step. `pick` chooses among the candidates at run time. `aim` restricts the
/// candidates to the ones the step makes sense for, so the run reaches deep states.
#[derive(Debug, Clone)]
pub enum Action {
    Submit(Box<JobSpec>),
    Tick,
    Observe {
        machine: usize,
        reading: usize,
        keep: u8,
        keep_all: bool,
    },
    Start {
        pick: usize,
        aim: bool,
    },
    Heartbeat {
        pick: usize,
        aim: bool,
    },
    Finish {
        pick: usize,
        aim: bool,
        exit: ExitStatus,
        cleanup: CleanupOutcome,
    },
    /// The failed cleanup of an attempt that has no reservation any more.
    FailLate {
        pick: usize,
    },
    Cancel {
        pick: usize,
    },
    Resolve {
        pick: usize,
        aim: bool,
        ran: bool,
    },
    ClearQuarantine {
        pick: usize,
        aim: bool,
    },
    Forget {
        machine: usize,
    },
    Configure {
        machine: usize,
        edit: Edit,
    },
    Restart,
}

/// What a changed configuration says about one machine. The rest is as the world has it.
#[derive(Debug, Clone, Copy)]
pub enum Edit {
    Nothing,
    Manual,
    OtherTrust,
}

#[derive(Debug, Clone)]
pub struct Step {
    pub advance: u64,
    pub action: Action,
}

fn exit_status() -> impl Strategy<Value = ExitStatus> {
    prop_oneof![
        4 => Just(ExitStatus::Code(0)),
        2 => Just(ExitStatus::Code(1)),
        1 => Just(ExitStatus::Signal(9)),
        1 => Just(ExitStatus::SourceUnavailable),
        1 => Just(ExitStatus::SourceMismatch),
        2 => Just(ExitStatus::NotStarted),
        2 => Just(ExitStatus::LeaseLost),
    ]
}

fn cleanup_outcome() -> impl Strategy<Value = CleanupOutcome> {
    prop_oneof![
        2 => Just(CleanupOutcome::Clean),
        1 => Just(CleanupOutcome::Failed {
            reason: "cleanup failed".to_owned(),
        }),
    ]
}

pub fn action() -> impl Strategy<Value = Action> {
    let pick = any::<usize>();
    let aim = proptest::bool::weighted(0.85);
    prop_oneof![
        6 => job_spec().prop_map(|spec| Action::Submit(Box::new(spec))),
        8 => Just(Action::Tick),
        6 => (0usize..4, 0usize..4, any::<u8>(), proptest::bool::weighted(0.6))
            .prop_map(|(machine, reading, keep, keep_all)| Action::Observe { machine, reading, keep, keep_all }),
        6 => (pick, aim).prop_map(|(pick, aim)| Action::Start { pick, aim }),
        3 => (pick, aim).prop_map(|(pick, aim)| Action::Heartbeat { pick, aim }),
        6 => (pick, aim, exit_status(), cleanup_outcome())
            .prop_map(|(pick, aim, exit, cleanup)| Action::Finish { pick, aim, exit, cleanup }),
        3 => pick.prop_map(|pick| Action::FailLate { pick }),
        1 => pick.prop_map(|pick| Action::Cancel { pick }),
        2 => (pick, aim, any::<bool>()).prop_map(|(pick, aim, ran)| Action::Resolve { pick, aim, ran }),
        2 => (pick, aim).prop_map(|(pick, aim)| Action::ClearQuarantine { pick, aim }),
        1 => (0usize..4).prop_map(|machine| Action::Forget { machine }),
        1 => (0usize..4, prop_oneof![Just(Edit::Nothing), Just(Edit::Manual), Just(Edit::OtherTrust)])
            .prop_map(|(machine, edit)| Action::Configure { machine, edit }),
        1 => Just(Action::Restart),
    ]
}

pub fn steps(length: std::ops::Range<usize>) -> impl Strategy<Value = Vec<Step>> {
    proptest::collection::vec(
        (prop_oneof![3 => 0u64..2_000, 1 => 0u64..40_000], action())
            .prop_map(|(advance, action)| Step { advance, action }),
        length,
    )
}

pub fn plan() -> impl Strategy<Value = (World, Vec<Step>)> {
    (world(), steps(10..100))
}

/// One applied event with its time and the effects it returned.
#[derive(Debug, Clone)]
pub struct Ran {
    pub now: Timestamp,
    pub event: Event,
    pub effects: Vec<Effect>,
}

fn nth<T: Clone>(items: &[T], pick: usize) -> Option<T> {
    (!items.is_empty()).then(|| items[pick % items.len()].clone())
}

/// The attempts a worker could talk about. Aimed: the current attempt of each job whose state
/// `wanted` accepts. Unaimed: every attempt of every job, plus one that never existed.
fn attempts(scheduler: &Scheduler, aim: bool, wanted: fn(&JobState) -> bool) -> Vec<AttemptId> {
    scheduler
        .jobs()
        .flat_map(|record| {
            let current = AttemptId {
                job: record.id,
                fence: record.last_fence,
            };
            let all = (1..=record.last_fence.0 + 1).map(move |fence| AttemptId {
                job: record.id,
                fence: Fence(fence),
            });
            if aim {
                if wanted(&record.state) {
                    vec![current]
                } else {
                    Vec::new()
                }
            } else {
                all.collect()
            }
        })
        .collect()
}

fn machine_id(world: &World, index: usize) -> (MachineId, usize) {
    let index = index % world.readings.len();
    (MachineId(format!("m{index}")), index)
}

/// Turns an abstract action into the event it means for the scheduler's current state.
pub fn event(world: &World, scheduler: &Scheduler, action: &Action) -> Option<Event> {
    Some(match action {
        Action::Submit(spec) => Event::Submit(spec.as_ref().clone()),
        Action::Tick => Event::Tick,
        Action::Observe {
            machine,
            reading,
            keep,
            keep_all,
        } => {
            let (id, index) = machine_id(world, *machine);
            let mut observation = nth(&world.readings[index], *reading)?;
            observation.live = scheduler
                .reservations()
                .filter(|reservation| reservation.machine == id)
                .enumerate()
                .filter(|(bit, _)| *keep_all || keep & (1 << (bit % 8)) != 0)
                .map(|(_, reservation)| reservation.attempt)
                .collect();
            Event::Observe(id, observation)
        }
        Action::Start { pick, aim } => Event::Started(nth(
            &attempts(scheduler, *aim, |state| matches!(state, JobState::Leased { .. })),
            *pick,
        )?),
        Action::Heartbeat { pick, aim } => Event::Heartbeat(nth(
            &attempts(scheduler, *aim, |state| matches!(state, JobState::Running { .. })),
            *pick,
        )?),
        Action::Finish {
            pick,
            aim,
            exit,
            cleanup,
        } => {
            let attempt = nth(
                &attempts(scheduler, *aim, |state| {
                    matches!(
                        state,
                        JobState::Running { .. } | JobState::NeedsConfirmation { .. } | JobState::Leased { .. }
                    )
                }),
                *pick,
            )?;
            // The service takes a report only from the machine the attempt is assigned to.
            let machine = scheduler.attempt_machine(attempt).cloned();
            Event::Finished {
                attempt,
                machine: machine.unwrap_or_else(|| machine_id(world, *pick).0),
                exit: *exit,
                cleanup: cleanup.clone(),
            }
        }
        Action::FailLate { pick } => {
            let existed = |attempt: &AttemptId| scheduler.attempt_machine(*attempt).is_some();
            let freed = |attempt: &AttemptId| !scheduler.reservations().any(|held| held.attempt == *attempt);
            let mut late = attempts(scheduler, false, |_| true);
            late.retain(|attempt| existed(attempt) && freed(attempt));
            let attempt = nth(&late, *pick)?;
            Event::Finished {
                attempt,
                machine: scheduler.attempt_machine(attempt)?.clone(),
                exit: ExitStatus::NotStarted,
                cleanup: CleanupOutcome::Failed {
                    reason: "cleanup failed late".to_owned(),
                },
            }
        }
        Action::Cancel { pick } => Event::Cancel(nth(
            &scheduler.jobs().map(|record| record.id).collect::<Vec<_>>(),
            *pick,
        )?),
        Action::Resolve { pick, aim, ran } => {
            let jobs: Vec<_> = scheduler
                .jobs()
                .filter(|record| !aim || matches!(record.state, JobState::NeedsConfirmation { .. }))
                .map(|record| record.id)
                .collect();
            Event::Resolve {
                job: nth(&jobs, *pick)?,
                ran: *ran,
            }
        }
        Action::ClearQuarantine { pick, aim } => {
            let open: Vec<_> = scheduler
                .quarantines()
                .map(|q| (q.machine.clone(), q.attempt))
                .collect();
            if *aim {
                let (machine, attempt) = nth(&open, *pick)?;
                Event::ClearQuarantine {
                    machine,
                    attempt,
                    operator: Principal::from("operator-test"),
                }
            } else {
                let (machine, _) = machine_id(world, *pick);
                let attempt = AttemptId {
                    job: fleet_sched::core::JobId((*pick % 5 + 1) as u64),
                    fence: Fence(1),
                };
                Event::ClearQuarantine {
                    machine,
                    attempt,
                    operator: Principal::from("operator-test"),
                }
            }
        }
        Action::Forget { machine } => Event::Forget(machine_id(world, *machine).0),
        Action::Configure { machine, edit } => {
            let mut config = world.config.clone();
            let spec = config.machines.get_mut(&machine_id(world, *machine).0)?;
            match edit {
                Edit::Nothing => {}
                Edit::Manual => spec.placement = PlacementMode::Manual,
                Edit::OtherTrust => {
                    spec.trust = match spec.trust {
                        TrustClass::Trusted => TrustClass::Disposable,
                        TrustClass::Disposable => TrustClass::Trusted,
                    }
                }
            }
            Event::Configured(Box::new(config))
        }
        Action::Restart => Event::Restarted,
    })
}

/// Drives a fresh scheduler through `steps`. `each` checks every step, given the state before,
/// the applied event and the state after.
pub fn run(
    world: &World,
    steps: &[Step],
    mut each: impl FnMut(&Scheduler, &Ran, &Scheduler) -> Checked,
) -> Result<(Scheduler, Vec<Ran>), String> {
    let mut scheduler = Scheduler::new(world.config.clone());
    let mut trace = Vec::new();
    let mut now = EPOCH;
    for step in steps {
        now = Timestamp(now.0 + step.advance);
        let Some(event) = event(world, &scheduler, &step.action) else {
            continue;
        };
        let before = scheduler.clone();
        let effects = scheduler.apply(now, event.clone());
        let ran = Ran { now, event, effects };
        each(&before, &ran, &scheduler)?;
        trace.push(ran);
    }
    Ok((scheduler, trace))
}
