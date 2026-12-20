//! The scheduler's state machine: jobs, reservations and the last observation of each machine.
//!
//! [`Scheduler::apply`] takes one timestamped [`Event`] and returns the [`Effect`]s the service
//! carries out. The same events at the same times give the same state, so the service rebuilds
//! the scheduler by replaying its event log.

use std::cmp::{Reverse, max};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::class::{ClassSpec, ClassTable};
use super::decision::{Decision, FleetView, JobRequest, MachineView};
use super::event::{Admission, Effect, Event, Ignored, Outcome, Refusal, SubmitError};
use super::ids::{AttemptId, Fence, HostId, IdempotencyKey, JobId, MachineId};
use super::job::{ExitStatus, JobSpec, JobState, RequeueCause, RetryClass, WaitReason};
use super::ledger::{Claim, Reservation, ReservationPhase};
use super::machine::{HostBudget, MachineSpec, Observation, Stamped};
use super::place::place;
use super::policy::Policy;
use super::units::Timestamp;

/// What the scheduler starts with: the policy, the class table and the fleet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The tunable values.
    pub policy: Policy,
    /// Every workload class.
    pub classes: ClassTable,
    /// Every machine, by id.
    pub machines: BTreeMap<MachineId, MachineSpec>,
    /// The budget of each physical host that runs Fleet machines as VMs.
    pub hosts: BTreeMap<HostId, HostBudget>,
}

/// One accepted job and its history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRecord {
    /// The job.
    pub id: JobId,
    /// What was submitted.
    pub spec: JobSpec,
    /// The class as it was when the job was accepted.
    pub class: ClassSpec,
    /// When the job was accepted.
    pub submitted: Timestamp,
    /// Where the job is now.
    pub state: JobState,
    /// The fence of the newest attempt. `Fence(0)` means no attempt yet.
    pub last_fence: Fence,
    /// The decision behind each attempt, by fence.
    pub placements: BTreeMap<Fence, Decision>,
    /// The newest decision that found no machine, while the job waits.
    pub waiting: Option<Decision>,
}

impl JobRecord {
    /// The job as `place` needs it.
    #[must_use]
    pub fn request(&self) -> JobRequest {
        JobRequest {
            id: self.id,
            spec: self.spec.clone(),
            class: self.class.clone(),
        }
    }
}

/// The scheduler's whole state. It reads no clock and does no I/O.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scheduler {
    config: Config,
    observations: BTreeMap<MachineId, Stamped<Observation>>,
    jobs: BTreeMap<JobId, JobRecord>,
    keys: BTreeMap<IdempotencyKey, JobId>,
    reservations: BTreeMap<AttemptId, Reservation>,
    next_job: JobId,
}

impl Scheduler {
    /// A scheduler with no jobs and no observations.
    #[must_use]
    pub fn new(config: Config) -> Scheduler {
        Scheduler {
            config,
            observations: BTreeMap::new(),
            jobs: BTreeMap::new(),
            keys: BTreeMap::new(),
            reservations: BTreeMap::new(),
            next_job: JobId(1),
        }
    }

    /// The configuration, with forgotten machines removed.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// One job's record.
    #[must_use]
    pub fn job(&self, id: JobId) -> Option<&JobRecord> {
        self.jobs.get(&id)
    }

    /// Every job, by id.
    pub fn jobs(&self) -> impl Iterator<Item = &JobRecord> {
        self.jobs.values()
    }

    /// Every reservation, by attempt.
    pub fn reservations(&self) -> impl Iterator<Item = &Reservation> {
        self.reservations.values()
    }

    /// The machine `attempt` was assigned to, if that attempt exists.
    #[must_use]
    pub fn attempt_machine(&self, attempt: AttemptId) -> Option<&MachineId> {
        self.jobs
            .get(&attempt.job)?
            .placements
            .get(&attempt.fence)?
            .choice
            .as_ref()
    }

    /// The newest decision about a job: why it waits, or why its newest attempt went where it did.
    #[must_use]
    pub fn explain(&self, id: JobId) -> Option<&Decision> {
        let record = self.jobs.get(&id)?;
        match record.state {
            JobState::Queued { .. } => record.waiting.as_ref(),
            JobState::Leased { .. }
            | JobState::Running { .. }
            | JobState::Succeeded { .. }
            | JobState::Failed { .. }
            | JobState::RanNoResult { .. }
            | JobState::Cancelled
            | JobState::NeedsConfirmation { .. } => record.placements.values().next_back().or(record.waiting.as_ref()),
        }
    }

    /// The fleet as `place` sees it now: every machine, its newest observation and its
    /// reservations.
    #[must_use]
    pub fn view(&self) -> FleetView {
        let machines = self
            .config
            .machines
            .iter()
            .map(|(id, spec)| {
                let claims = self
                    .reservations
                    .values()
                    .filter(|reservation| &reservation.machine == id)
                    .cloned()
                    .map(Claim::Reservation)
                    .collect();
                (
                    id.clone(),
                    MachineView {
                        spec: spec.clone(),
                        observation: self.observations.get(id).cloned(),
                        claims,
                    },
                )
            })
            .collect();
        FleetView {
            policy: self.config.policy,
            machines,
            hosts: self.config.hosts.clone(),
        }
    }

    /// The attempts the worker on `machine` must stop. Each still holds a reservation there, and
    /// its job has moved on from it: the job was cancelled, went back to the queue, or has a newer
    /// attempt. The orders come from the state, so a lost answer or a restart loses none.
    #[must_use]
    pub fn stops(&self, machine: &MachineId) -> Vec<AttemptId> {
        self.reservations
            .values()
            .filter(|reservation| &reservation.machine == machine)
            .map(|reservation| reservation.attempt)
            .filter(|attempt| {
                self.jobs.get(&attempt.job).is_none_or(|record| match &record.state {
                    JobState::Queued { .. } | JobState::Cancelled => true,
                    JobState::Leased { fence, .. }
                    | JobState::Running { fence, .. }
                    | JobState::NeedsConfirmation { fence, .. }
                    | JobState::Succeeded { fence }
                    | JobState::Failed { fence, .. }
                    | JobState::RanNoResult { fence } => *fence != attempt.fence,
                })
            })
            .collect()
    }

    /// Queued jobs in the order `Tick` places them: highest priority first, where a job gains one
    /// step for each aging interval it has waited, then longest wait, then lowest id.
    #[must_use]
    pub fn queue(&self, now: Timestamp) -> Vec<JobId> {
        let policy = &self.config.policy;
        let mut queued: Vec<(Reverse<u64>, Timestamp, JobId)> = self
            .jobs
            .values()
            .filter_map(|record| match record.state {
                JobState::Queued { since, .. } => Some((
                    Reverse(u64::from(record.spec.priority.0).saturating_add(policy.aging_steps(since, now))),
                    since,
                    record.id,
                )),
                _ => None,
            })
            .collect();
        queued.sort_unstable();
        queued.into_iter().map(|(_, _, id)| id).collect()
    }

    /// Applies one event that arrived at `now` and returns what the service must do.
    pub fn apply(&mut self, now: Timestamp, event: Event) -> Vec<Effect> {
        let mut effects = Vec::new();
        match event {
            Event::Submit(spec) => self.submit(now, spec, &mut effects),
            Event::Observe(machine, observation) => self.observe(now, machine, observation, &mut effects),
            Event::Tick => {
                self.expire_pending(now, &mut effects);
                self.expire_leases(now, &mut effects);
                self.place_queue(now, &mut effects);
            }
            Event::Started(attempt) => effects.push(self.start(now, attempt)),
            Event::Heartbeat(attempt) => effects.push(self.heartbeat(now, attempt)),
            Event::Finished { attempt, exit } => self.finish(now, attempt, exit, &mut effects),
            Event::Cancel(job) => self.cancel(job, &mut effects),
            Event::Resolve { job, ran } => self.resolve(now, job, ran, &mut effects),
            Event::Forget(machine) => self.forget(now, machine, &mut effects),
            Event::Restarted => self.restart(now),
        }
        effects
    }

    fn submit(&mut self, now: Timestamp, spec: JobSpec, effects: &mut Vec<Effect>) {
        if let Some(&job) = self.keys.get(&spec.key) {
            effects.push(Effect::Accepted {
                key: spec.key,
                job,
                admission: Admission::Existing,
            });
            return;
        }
        let Some(class) = self.config.classes.get(&spec.class).cloned() else {
            let reason = SubmitError::UnknownClass(spec.class.clone());
            effects.push(Effect::Rejected { key: spec.key, reason });
            return;
        };
        let id = self.next_job;
        self.next_job = JobId(id.0.saturating_add(1));
        self.keys.insert(spec.key.clone(), id);
        effects.push(Effect::Accepted {
            key: spec.key.clone(),
            job: id,
            admission: Admission::New,
        });
        self.jobs.insert(
            id,
            JobRecord {
                id,
                spec,
                class,
                submitted: now,
                state: JobState::Queued {
                    since: now,
                    reason: WaitReason::Submitted,
                },
                last_fence: Fence(0),
                placements: BTreeMap::new(),
                waiting: None,
            },
        );
    }

    /// Stores the observation and ends every live reservation on the machine whose attempt the
    /// worker no longer finds.
    fn observe(&mut self, now: Timestamp, machine: MachineId, observation: Observation, effects: &mut Vec<Effect>) {
        if !self.config.machines.contains_key(&machine) {
            effects.push(Effect::Ignored(Ignored::UnknownMachine(machine)));
            return;
        }
        self.reservations.retain(|attempt, reservation| {
            let ended = reservation.machine == machine
                && reservation.phase == ReservationPhase::Live
                && !observation.live.contains(attempt);
            if ended {
                effects.push(Effect::Released {
                    attempt: *attempt,
                    machine: machine.clone(),
                });
            }
            !ended
        });
        self.observations.insert(
            machine,
            Stamped {
                at: now,
                value: observation,
            },
        );
    }

    /// Drops each pending reservation whose start time ran out. Its attempt never started, because
    /// a worker runs an attempt only after `Started` is accepted, so the job is queued again.
    fn expire_pending(&mut self, now: Timestamp, effects: &mut Vec<Effect>) {
        let expired: Vec<Reservation> = self
            .reservations
            .values()
            .filter(|reservation| matches!(reservation.phase, ReservationPhase::Pending { until } if until <= now))
            .cloned()
            .collect();
        for reservation in expired {
            let attempt = reservation.attempt;
            self.reservations.remove(&attempt);
            effects.push(Effect::Released {
                attempt,
                machine: reservation.machine.clone(),
            });
            if let Some(record) = self.jobs.get_mut(&attempt.job)
                && matches!(record.state, JobState::Leased { fence, .. } if fence == attempt.fence)
            {
                effects.push(Effect::StopAttempt {
                    attempt,
                    machine: reservation.machine,
                });
                requeue(record, now, RequeueCause::NeverStarted, effects);
            }
        }
    }

    /// Ends running attempts whose lease ran out. An `Idempotent` job is queued again after the
    /// margin. An `AtMostOnce` job needs confirmation. Reservations stay until the machine reports.
    fn expire_leases(&mut self, now: Timestamp, effects: &mut Vec<Effect>) {
        let policy = self.config.policy;
        for record in self.jobs.values_mut() {
            let JobState::Running {
                machine,
                fence,
                expires,
            } = &record.state
            else {
                continue;
            };
            let attempt = AttemptId {
                job: record.id,
                fence: *fence,
            };
            match record.spec.retry {
                RetryClass::Idempotent if now >= *expires + policy.requeue_margin => {
                    effects.push(Effect::StopAttempt {
                        attempt,
                        machine: machine.clone(),
                    });
                    requeue(record, now, RequeueCause::LeaseExpired, effects);
                }
                RetryClass::AtMostOnce if now >= *expires => {
                    let machine = machine.clone();
                    effects.push(Effect::NeedsConfirmation {
                        attempt,
                        machine: machine.clone(),
                    });
                    record.state = JobState::NeedsConfirmation {
                        machine,
                        fence: attempt.fence,
                    };
                }
                RetryClass::Idempotent | RetryClass::AtMostOnce => {}
            }
        }
    }

    /// Places queued jobs in queue order. Each placement counts the reservations made before it
    /// in the same round. A job that has aged past the hold limit and still finds no machine holds
    /// its own demand on its best machine for the rest of the round, so later jobs use only the
    /// rest of that machine.
    fn place_queue(&mut self, now: Timestamp, effects: &mut Vec<Effect>) {
        let policy = self.config.policy;
        let mut view = self.view();
        for id in self.queue(now) {
            let Some(record) = self.jobs.get_mut(&id) else {
                continue;
            };
            let request = record.request();
            let decision = place(&request, &view, now);
            let Some(machine) = decision.choice.clone() else {
                let JobState::Queued { since, reason } = &mut record.state else {
                    continue;
                };
                *reason = match decision.closest() {
                    Some((machine, exclusion)) => WaitReason::Blocked {
                        machine: machine.clone(),
                        exclusion: exclusion.clone(),
                    },
                    None => WaitReason::NoMachines,
                };
                if policy.is_aged(*since, now)
                    && let Some(best) = place(&request, &view.without_fleet_work(), now).choice
                    && let Some(held) = view.machines.get_mut(&best)
                {
                    held.claims.push(Claim::Hold {
                        job: id,
                        demand: request.demand(),
                    });
                }
                record.waiting = Some(decision);
                continue;
            };

            let fence = record.last_fence.next();
            let attempt = AttemptId { job: id, fence };
            let until = now + policy.start_within;
            let reservation = Reservation {
                attempt,
                machine: machine.clone(),
                demand: request.demand(),
                phase: ReservationPhase::Pending { until },
            };
            if let Some(chosen) = view.machines.get_mut(&machine) {
                chosen.claims.push(Claim::Reservation(reservation.clone()));
            }
            self.reservations.insert(attempt, reservation);
            record.last_fence = fence;
            record.state = JobState::Leased {
                machine: machine.clone(),
                fence,
                expires: until,
            };
            record.placements.insert(fence, decision);
            record.waiting = None;
            effects.push(Effect::Assign {
                attempt,
                machine,
                demand: request.demand(),
                start_by: until,
            });
        }
    }

    /// Answers a worker that asks to start an attempt. Only the current attempt of a leased job
    /// may start. Asking again for a running attempt gets the same answer.
    fn start(&mut self, now: Timestamp, attempt: AttemptId) -> Effect {
        let lease = self.config.policy.lease;
        let Some(record) = self.jobs.get_mut(&attempt.job) else {
            return Effect::Refused {
                attempt,
                refusal: Refusal::UnknownJob,
            };
        };
        match &record.state {
            JobState::Leased { machine, fence, .. } if *fence == attempt.fence => {
                let lease_until = now + lease;
                record.state = JobState::Running {
                    machine: machine.clone(),
                    fence: *fence,
                    expires: lease_until,
                };
                if let Some(reservation) = self.reservations.get_mut(&attempt) {
                    reservation.phase = ReservationPhase::Live;
                }
                Effect::StartAccepted { attempt, lease_until }
            }
            JobState::Running { fence, expires, .. } if *fence == attempt.fence => Effect::StartAccepted {
                attempt,
                lease_until: *expires,
            },
            state => Effect::Refused {
                attempt,
                refusal: refusal(state),
            },
        }
    }

    fn heartbeat(&mut self, now: Timestamp, attempt: AttemptId) -> Effect {
        let lease = self.config.policy.lease;
        let Some(record) = self.jobs.get_mut(&attempt.job) else {
            return Effect::Refused {
                attempt,
                refusal: Refusal::UnknownJob,
            };
        };
        match &mut record.state {
            JobState::Running { fence, expires, .. } if *fence == attempt.fence => {
                *expires = now + lease;
                Effect::LeaseRenewed {
                    attempt,
                    lease_until: *expires,
                }
            }
            JobState::NeedsConfirmation { fence, .. } if *fence == attempt.fence => Effect::Refused {
                attempt,
                refusal: Refusal::LeaseLapsed,
            },
            state => Effect::Refused {
                attempt,
                refusal: refusal(state),
            },
        }
    }

    /// Accepts the result of the job's current attempt, once. A leased attempt may report only
    /// that it never ran. A result for any other attempt changes nothing. An `Idempotent` attempt
    /// that the worker stopped for its lease is queued again, like one whose lease ran out here.
    fn finish(&mut self, now: Timestamp, attempt: AttemptId, exit: ExitStatus, effects: &mut Vec<Effect>) {
        let Some(record) = self.jobs.get_mut(&attempt.job) else {
            effects.push(Effect::Refused {
                attempt,
                refusal: Refusal::UnknownJob,
            });
            return;
        };
        let current = match &record.state {
            JobState::Running { fence, .. } | JobState::NeedsConfirmation { fence, .. } => *fence == attempt.fence,
            JobState::Leased { fence, machine, .. } => {
                let never_ran = matches!(
                    exit,
                    ExitStatus::NotStarted | ExitStatus::SourceUnavailable | ExitStatus::SourceMismatch
                );
                if *fence == attempt.fence && never_ran && self.reservations.remove(&attempt).is_some() {
                    effects.push(Effect::Released {
                        attempt,
                        machine: machine.clone(),
                    });
                }
                *fence == attempt.fence && never_ran
            }
            JobState::Succeeded { fence } | JobState::Failed { fence, .. } | JobState::RanNoResult { fence }
                if *fence == attempt.fence =>
            {
                effects.push(Effect::Refused {
                    attempt,
                    refusal: Refusal::AlreadyRecorded,
                });
                return;
            }
            JobState::Queued { .. }
            | JobState::Succeeded { .. }
            | JobState::Failed { .. }
            | JobState::RanNoResult { .. }
            | JobState::Cancelled => false,
        };
        if !current {
            effects.push(Effect::Refused {
                attempt,
                refusal: refusal(&record.state),
            });
            return;
        }
        let (state, outcome) = match exit {
            ExitStatus::NotStarted => {
                requeue(record, now, RequeueCause::WorkerNotStarted, effects);
                return;
            }
            ExitStatus::LeaseLost if record.spec.retry == RetryClass::Idempotent => {
                requeue(record, now, RequeueCause::LeaseExpired, effects);
                return;
            }
            ExitStatus::Code(0) => (JobState::Succeeded { fence: attempt.fence }, Outcome::Succeeded),
            ExitStatus::Code(_)
            | ExitStatus::Signal(_)
            | ExitStatus::LeaseLost
            | ExitStatus::SourceUnavailable
            | ExitStatus::SourceMismatch => (
                JobState::Failed {
                    fence: attempt.fence,
                    exit,
                },
                Outcome::Failed(exit),
            ),
        };
        record.state = state;
        effects.push(Effect::ResultAccepted { attempt, outcome });
    }

    fn cancel(&mut self, job: JobId, effects: &mut Vec<Effect>) {
        let Some(record) = self.jobs.get_mut(&job) else {
            effects.push(Effect::Ignored(Ignored::UnknownJob(job)));
            return;
        };
        match &record.state {
            JobState::Queued { .. } => {}
            JobState::Leased { machine, fence, .. } => {
                let attempt = AttemptId { job, fence: *fence };
                if self.reservations.remove(&attempt).is_some() {
                    effects.push(Effect::Released {
                        attempt,
                        machine: machine.clone(),
                    });
                }
                effects.push(Effect::StopAttempt {
                    attempt,
                    machine: machine.clone(),
                });
            }
            JobState::Running { machine, fence, .. } | JobState::NeedsConfirmation { machine, fence } => {
                effects.push(Effect::StopAttempt {
                    attempt: AttemptId { job, fence: *fence },
                    machine: machine.clone(),
                });
            }
            JobState::Succeeded { .. }
            | JobState::Failed { .. }
            | JobState::RanNoResult { .. }
            | JobState::Cancelled => {
                effects.push(Effect::Ignored(Ignored::JobEnded(job)));
                return;
            }
        }
        record.state = JobState::Cancelled;
        effects.push(Effect::Cancelled { job });
    }

    fn resolve(&mut self, now: Timestamp, job: JobId, ran: bool, effects: &mut Vec<Effect>) {
        let Some(record) = self.jobs.get_mut(&job) else {
            effects.push(Effect::Ignored(Ignored::UnknownJob(job)));
            return;
        };
        let JobState::NeedsConfirmation { fence, .. } = record.state else {
            effects.push(Effect::Ignored(Ignored::NothingToResolve(job)));
            return;
        };
        if ran {
            record.state = JobState::RanNoResult { fence };
            effects.push(Effect::ResultAccepted {
                attempt: AttemptId { job, fence },
                outcome: Outcome::RanNoResult,
            });
        } else {
            requeue(record, now, RequeueCause::ResolvedNotRun, effects);
        }
    }

    /// Removes a machine for good with its observation and reservations. A job that had not
    /// started there is queued again. A running `Idempotent` job is queued again. A running
    /// `AtMostOnce` job needs confirmation.
    fn forget(&mut self, now: Timestamp, machine: MachineId, effects: &mut Vec<Effect>) {
        if self.config.machines.remove(&machine).is_none() {
            effects.push(Effect::Ignored(Ignored::UnknownMachine(machine)));
            return;
        }
        self.observations.remove(&machine);
        self.reservations.retain(|attempt, reservation| {
            let gone = reservation.machine == machine;
            if gone {
                effects.push(Effect::Released {
                    attempt: *attempt,
                    machine: machine.clone(),
                });
            }
            !gone
        });
        for record in self.jobs.values_mut() {
            match &record.state {
                JobState::Leased { machine: on, .. } if *on == machine => {
                    requeue(record, now, RequeueCause::MachineForgotten, effects);
                }
                JobState::Running { machine: on, fence, .. } if *on == machine => match record.spec.retry {
                    RetryClass::Idempotent => requeue(record, now, RequeueCause::MachineForgotten, effects),
                    RetryClass::AtMostOnce => {
                        let fence = *fence;
                        let attempt = AttemptId { job: record.id, fence };
                        effects.push(Effect::NeedsConfirmation {
                            attempt,
                            machine: machine.clone(),
                        });
                        record.state = JobState::NeedsConfirmation {
                            machine: machine.clone(),
                            fence,
                        };
                    }
                },
                _ => {}
            }
        }
    }

    /// Gives every lease and every pending start one more full period from `now`.
    fn restart(&mut self, now: Timestamp) {
        let policy = self.config.policy;
        for record in self.jobs.values_mut() {
            match &mut record.state {
                JobState::Running { expires, .. } => *expires = max(*expires, now + policy.lease),
                JobState::Leased { expires, .. } => *expires = max(*expires, now + policy.start_within),
                _ => {}
            }
        }
        for reservation in self.reservations.values_mut() {
            if let ReservationPhase::Pending { until } = &mut reservation.phase {
                *until = max(*until, now + policy.start_within);
            }
        }
    }
}

fn requeue(record: &mut JobRecord, now: Timestamp, cause: RequeueCause, effects: &mut Vec<Effect>) {
    record.state = JobState::Queued {
        since: now,
        reason: WaitReason::Retrying(cause),
    };
    effects.push(Effect::Requeued { job: record.id, cause });
}

fn refusal(state: &JobState) -> Refusal {
    match state {
        JobState::Cancelled => Refusal::Cancelled,
        _ => Refusal::NotCurrent,
    }
}
