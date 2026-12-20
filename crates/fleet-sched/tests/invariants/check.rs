//! Each invariant, stated once as a checker. A checker returns `Err` with a sentence that says
//! what broke.
//!
//! The checkers restate the rules from `docs/SCHEDULER.md` on their own. They do not call the
//! library's admission code, so a bug there cannot hide from them.

use std::collections::{BTreeMap, BTreeSet};

use fleet_sched::core::{
    AttemptId, Claim, CleanupOutcome, Config, Decision, Demand, Effect, Event, ExitStatus, FleetView, HostId, JobId,
    JobRequest, JobState, MachineId, MachineSpec, MachineView, PlacementMode, ReservationPhase, RetryClass, Scheduler,
    Scope, Timestamp, Verdict, place,
};

use crate::run::Ran;

pub type Checked = Result<(), String>;

fn claimed(machine: &MachineView) -> Demand {
    machine
        .claims
        .iter()
        .map(Claim::demand)
        .fold(Demand::default(), |sum, demand| sum + demand)
}

fn non_quarantined_claimed(machine: &MachineView) -> Demand {
    machine
        .claims
        .iter()
        .filter(|claim| match claim {
            Claim::Reservation(reservation) => !machine
                .quarantines
                .iter()
                .any(|q| q.attempt == reservation.attempt && q.machine == reservation.machine),
            Claim::Hold { .. } => true,
        })
        .map(Claim::demand)
        .fold(Demand::default(), |sum, demand| sum + demand)
}

/// Invariants 1 and 4 on one machine: its non-quarantined claims plus its protected share fit
/// its capacity (and when the machine has no open quarantines, all claims fit). A late failed
/// cleanup can recharge a previously released attempt onto a machine that already placed another
/// job; placement itself is still bounded by `chosen_has_room` against total claims.
pub fn machine_within_capacity(view: &FleetView, id: &MachineId) -> Checked {
    let machine = &view.machines[id];
    let spec = &machine.spec;
    let held = if machine.quarantines.is_empty() {
        claimed(machine)
    } else {
        non_quarantined_claimed(machine)
    };
    if spec.protected.cpu.0 + held.cpu.0 > spec.cores.0 {
        return Err(format!(
            "{id} is overcommitted on CPU: {} protected plus {} claimed is more than {} cores.",
            spec.protected.cpu.0, held.cpu.0, spec.cores.0
        ));
    }
    if let Some(observation) = &machine.observation
        && spec.protected.memory.0 + held.memory.0 > observation.value.memory_total.0
    {
        return Err(format!(
            "{id} is overcommitted on memory: {} MiB protected plus {} MiB claimed is more than {} MiB.",
            spec.protected.memory.0, held.memory.0, observation.value.memory_total.0
        ));
    }
    Ok(())
}

/// Invariant 1 on one physical host: its guests' claims fit its budget (excluding late-recharged
/// quarantine claims on already-quarantined guests; placement still checks total claims via
/// `chosen_has_room`).
pub fn host_within_budget(view: &FleetView, host: &HostId) -> Checked {
    let Some(budget) = view.hosts.get(host) else {
        return Ok(());
    };
    let held = view
        .machines
        .values()
        .filter(|machine| machine.spec.physical_host.as_ref() == Some(host))
        .map(|machine| {
            if machine.quarantines.is_empty() {
                claimed(machine)
            } else {
                non_quarantined_claimed(machine)
            }
        })
        .fold(Demand::default(), |sum, demand| sum + demand);
    if held.cpu > budget.cpu || held.memory > budget.memory {
        return Err(format!(
            "The guests of {host} claim more than its budget: {held:?} against {budget:?}."
        ));
    }
    Ok(())
}

/// Invariants 1 and 4 over a whole view: no machine and no physical host is overcommitted.
pub fn no_overcommit(view: &FleetView) -> Checked {
    for id in view.machines.keys() {
        machine_within_capacity(view, id)?;
    }
    for host in view.hosts.keys() {
        host_within_budget(view, host)?;
    }
    Ok(())
}

/// Invariant 1 for one decision: the chosen machine and its host still fit after the job's claim.
pub fn chosen_has_room(decision: &Decision) -> Checked {
    let Some(chosen) = &decision.choice else {
        return Ok(());
    };
    let mut view = decision.inputs.view.clone();
    let machine = view.machines.get_mut(chosen).ok_or("The choice is not in the view.")?;
    machine.claims.push(Claim::Hold {
        job: decision.inputs.job.id,
        demand: decision.inputs.job.demand(),
    });
    let host = machine.spec.physical_host.clone();
    machine_within_capacity(&view, chosen)?;
    if let Some(host) = host {
        if !view.hosts.contains_key(&host) {
            return Err(format!("{chosen} runs on {host}, which has no budget."));
        }
        host_within_budget(&view, &host)?;
    }
    Ok(())
}

/// Invariant 2: the chosen machine has an observation younger than the stale limit.
pub fn chosen_is_fresh(decision: &Decision) -> Checked {
    let Some(chosen) = &decision.choice else {
        return Ok(());
    };
    let view = &decision.inputs.view;
    let Some(observation) = &view.machines[chosen].observation else {
        return Err(format!("{chosen} was chosen with no observation."));
    };
    let age = decision.inputs.now.0.saturating_sub(observation.at.0);
    if age >= view.policy.stale_after.0 {
        return Err(format!("{chosen} was chosen with an observation {age} ms old."));
    }
    Ok(())
}

fn compatible(job: &JobRequest, spec: &MachineSpec) -> bool {
    let needs = &job.class.needs;
    let os = match &needs.os {
        Scope::Any => true,
        Scope::Only(set) => set.contains(&spec.os),
    };
    let arch = match &needs.arch {
        Scope::Any => true,
        Scope::Only(set) => set.contains(&spec.arch),
    };
    let gpu = needs
        .gpu
        .is_none_or(|kind| spec.gpu.is_some_and(|gpu| gpu.kind() == kind));
    os && arch && gpu && needs.capabilities.is_subset(&spec.capabilities)
}

fn permitted(job: &JobRequest, spec: &MachineSpec) -> bool {
    let class = match &spec.allowed.classes {
        Scope::Any => true,
        Scope::Only(set) => set.contains(&job.spec.class),
    };
    let project = match (&spec.allowed.projects, &job.spec.project) {
        (Scope::Any, _) => true,
        (Scope::Only(set), Some(project)) => set.contains(project),
        (Scope::Only(_), None) => false,
    };
    class && project
}

/// Invariant 3: the chosen machine is compatible with the class and permitted for the job.
pub fn chosen_is_compatible_and_permitted(decision: &Decision) -> Checked {
    let Some(chosen) = &decision.choice else {
        return Ok(());
    };
    let spec = &decision.inputs.view.machines[chosen].spec;
    if !compatible(&decision.inputs.job, spec) {
        return Err(format!("{chosen} was chosen but is not compatible with the class."));
    }
    if !permitted(&decision.inputs.job, spec) {
        return Err(format!("{chosen} was chosen but does not permit the class or project."));
    }
    Ok(())
}

/// B1: the chosen machine matches the job's required trust class.
pub fn chosen_matches_trust(decision: &Decision) -> Checked {
    let Some(chosen) = &decision.choice else {
        return Ok(());
    };
    let machine_trust = decision.inputs.view.machines[chosen].spec.trust;
    let job_trust = decision.inputs.job.spec.trust;
    if machine_trust != job_trust {
        return Err(format!(
            "{chosen} has trust class {machine_trust}, but job {} requires {job_trust}.",
            decision.inputs.job.id
        ));
    }
    Ok(())
}

/// B2: a machine marked `placement = "manual"` is never chosen automatically.
pub fn chosen_is_automatic(decision: &Decision) -> Checked {
    let Some(chosen) = &decision.choice else {
        return Ok(());
    };
    if decision.inputs.view.machines[chosen].spec.placement == PlacementMode::Manual {
        return Err(format!(
            "{chosen} is manual-only and must never be chosen automatically."
        ));
    }
    Ok(())
}

/// B4: a quarantined machine receives no new placement.
pub fn chosen_is_not_quarantined(decision: &Decision) -> Checked {
    let Some(chosen) = &decision.choice else {
        return Ok(());
    };
    if !decision.inputs.view.machines[chosen].quarantines.is_empty() {
        return Err(format!("{chosen} is quarantined and must receive no new placement."));
    }
    Ok(())
}

/// The choice rule: a job with an eligible machine gets one, and the choice is eligible and
/// within the tolerance of the best estimate.
pub fn choice_follows_rule(decision: &Decision) -> Checked {
    let estimates: Vec<(&MachineId, u64)> = decision
        .verdicts
        .iter()
        .filter_map(|(id, verdict)| match verdict {
            Verdict::Eligible(fit) => Some((id, fit.estimate.0)),
            Verdict::Excluded(_) => None,
        })
        .collect();
    let best = estimates.iter().map(|(_, estimate)| *estimate).min();
    match (&decision.choice, best) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err("A machine was eligible, and the decision chose none.".to_owned()),
        (Some(chosen), None) => Err(format!("{chosen} was chosen, and no machine was eligible.")),
        (Some(chosen), Some(best)) => {
            let (_, estimate) = estimates
                .iter()
                .find(|(id, _)| *id == chosen)
                .ok_or(format!("{chosen} was chosen but is not eligible."))?;
            let tolerance = u128::from(decision.inputs.view.policy.near_best.0) + 1000;
            if u128::from(*estimate) * 1000 > u128::from(best) * tolerance {
                return Err(format!(
                    "{chosen} was chosen at {estimate} ms, beyond the tolerance of {best} ms."
                ));
            }
            Ok(())
        }
    }
}

/// Invariant 10: replaying `place` on the stored inputs gives the stored decision.
pub fn replays(decision: &Decision) -> Checked {
    if decision.replay() != *decision {
        return Err(format!(
            "Replaying the decision for job {} gave a different answer.",
            decision.inputs.job.id
        ));
    }
    Ok(())
}

/// Every checker that applies to one decision.
pub fn decision(decision: &Decision) -> Checked {
    chosen_is_fresh(decision)?;
    chosen_is_compatible_and_permitted(decision)?;
    chosen_matches_trust(decision)?;
    chosen_is_automatic(decision)?;
    chosen_is_not_quarantined(decision)?;
    chosen_has_room(decision)?;
    choice_follows_rule(decision)?;
    replays(decision)
}

/// Invariant 6, first half: a worker message about an attempt that is not the job's newest one
/// never changes any job record. When cleanup failed for an unreconciled old assignment, it opens
/// that quarantine and holds its recorded charge without altering any job; when cleanup is clean
/// for an unreconciled old assignment, it only reconciles that assignment record; otherwise it
/// changes nothing at all.
pub fn old_result_changes_nothing(before: &Scheduler, ran: &Ran, after: &Scheduler) -> Checked {
    let Event::Finished { attempt, cleanup, .. } = &ran.event else {
        return Ok(());
    };
    let Some(record) = before.job(attempt.job) else {
        return Ok(());
    };
    if attempt.fence == record.last_fence {
        return Ok(());
    }
    let unreconciled = before.assignment(*attempt).cloned();
    match (cleanup, unreconciled) {
        (CleanupOutcome::Failed { .. }, Some(assignment)) => {
            if before.jobs().collect::<Vec<_>>() != after.jobs().collect::<Vec<_>>() {
                return Err(format!("A result for old attempt {attempt} changed a job record."));
            }
            if !after.is_attempt_quarantined(&assignment.machine, *attempt) {
                return Err(format!(
                    "Failed cleanup for old attempt {attempt} did not quarantine {}.",
                    assignment.machine
                ));
            }
            if !after.reservations().any(|r| {
                r.machine == assignment.machine && r.attempt == *attempt && r.demand == assignment.demand
            }) {
                return Err(format!(
                    "Failed cleanup for old attempt {attempt} did not hold its recorded demand on {}.",
                    assignment.machine
                ));
            }
            Ok(())
        }
        (CleanupOutcome::Clean, Some(_)) => {
            if before.jobs().collect::<Vec<_>>() != after.jobs().collect::<Vec<_>>() {
                return Err(format!("A clean result for old attempt {attempt} changed a job record."));
            }
            if before.reservations().collect::<Vec<_>>() != after.reservations().collect::<Vec<_>>() {
                return Err(format!("A clean result for old attempt {attempt} changed reservations."));
            }
            if before.quarantines().collect::<Vec<_>>() != after.quarantines().collect::<Vec<_>>() {
                return Err(format!("A clean result for old attempt {attempt} changed quarantines."));
            }
            Ok(())
        }
        _ => {
            if before != after {
                return Err(format!("A result for old attempt {attempt} changed the scheduler."));
            }
            Ok(())
        }
    }
}

/// B4 / F2.1: failed cleanup for any unreconciled assignment always opens a quarantine on its
/// recorded machine and holds its recorded demand charged (even when the reservation was already
/// dropped by cancel, preparation expiry, or an observation that omitted the attempt). Quarantined
/// machines receive no new placement, and open quarantines keep their attempt's reservation charged.
pub fn quarantine_holds_machine_and_reservation(before: &Scheduler, ran: &Ran, after: &Scheduler) -> Checked {
    for effect in &ran.effects {
        if let Effect::Assign { machine, attempt, .. } = effect
            && before.is_quarantined(machine)
        {
            return Err(format!(
                "Attempt {attempt} was assigned to quarantined machine {machine}."
            ));
        }
    }
    for q in before.quarantines() {
        if after.is_attempt_quarantined(&q.machine, q.attempt) {
            let still_has_res = after
                .reservations()
                .any(|r| r.machine == q.machine && r.attempt == q.attempt && r.demand == q.demand);
            if !still_has_res {
                return Err(format!(
                    "Quarantined attempt {} on {} lost its charged reservation ({:?}) while quarantine stayed open.",
                    q.attempt, q.machine, q.demand
                ));
            }
        }
    }
    if let Event::Finished {
        attempt,
        cleanup: CleanupOutcome::Failed { .. },
        ..
    } = &ran.event
        && let Some(assignment) = before.assignment(*attempt)
    {
        if !after.is_attempt_quarantined(&assignment.machine, *attempt) {
            return Err(format!(
                "Failed cleanup for attempt {attempt} did not open a quarantine on {}.",
                assignment.machine
            ));
        }
        if !after
            .reservations()
            .any(|r| r.machine == assignment.machine && r.attempt == *attempt && r.demand == assignment.demand)
        {
            return Err(format!(
                "Failed cleanup for attempt {attempt} did not charge {:?} on {}.",
                assignment.demand, assignment.machine
            ));
        }
    }
    Ok(())
}

/// B5 / F2.2: only an operator `ClearQuarantine` event closes an open quarantine, even when the
/// machine is removed or forgotten from the active configuration.
pub fn only_operator_closes_quarantine(before: &Scheduler, ran: &Ran, after: &Scheduler) -> Checked {
    for q in before.quarantines() {
        if !after.is_attempt_quarantined(&q.machine, q.attempt) {
            let cleared_by_operator = matches!(
                &ran.event,
                Event::ClearQuarantine { machine, attempt, .. }
                    if machine == &q.machine && *attempt == q.attempt
            );
            if !cleared_by_operator {
                return Err(format!(
                    "Quarantine ({}, {}) was closed by {:?} instead of an operator ClearQuarantine event.",
                    q.machine, q.attempt, ran.event
                ));
            }
        }
    }
    Ok(())
}

/// Independent trace oracle: computes the expected open quarantines and charged demands directly
/// from the event trace (never from the scheduler's internal quarantine map) and asserts the
/// scheduler matches exactly.
pub fn quarantine_oracle_matches(trace: &[Ran], scheduler: &Scheduler) -> Checked {
    let mut assignments: BTreeMap<AttemptId, (MachineId, Demand)> = BTreeMap::new();
    let mut leased: BTreeSet<AttemptId> = BTreeSet::new();
    let mut expected: BTreeMap<(MachineId, AttemptId), Demand> = BTreeMap::new();

    for ran in trace {
        match &ran.event {
            Event::Finished { attempt, exit, cleanup } => match cleanup {
                CleanupOutcome::Failed { .. } => {
                    if let Some((machine, demand)) = assignments.get(attempt).cloned() {
                        expected.entry((machine, *attempt)).or_insert(demand);
                    }
                }
                CleanupOutcome::Clean => {
                    let refused_leased = leased.contains(attempt) && !exit.never_ran();
                    let is_open = expected.keys().any(|(_, open_attempt)| open_attempt == attempt);
                    if !refused_leased && !is_open {
                        assignments.remove(attempt);
                    }
                }
            },
            Event::OpenQuarantine {
                machine,
                attempt,
                demand,
                ..
            } => {
                assignments.entry(*attempt).or_insert((machine.clone(), *demand));
                expected.entry((machine.clone(), *attempt)).or_insert(*demand);
            }
            Event::ClearQuarantine { machine, attempt, .. } => {
                if expected.remove(&(machine.clone(), *attempt)).is_some() {
                    assignments.remove(attempt);
                }
            }
            _ => {}
        }
        for effect in &ran.effects {
            match effect {
                Effect::Assign {
                    attempt,
                    machine,
                    demand,
                    ..
                } => {
                    assignments.insert(*attempt, (machine.clone(), *demand));
                    leased.insert(*attempt);
                }
                Effect::StartAccepted { attempt, .. }
                | Effect::ResultAccepted { attempt, .. }
                | Effect::StopAttempt { attempt, .. }
                | Effect::NeedsConfirmation { attempt, .. } => {
                    leased.remove(attempt);
                }
                Effect::Requeued { job, .. } | Effect::Cancelled { job } => {
                    leased.retain(|attempt| attempt.job != *job);
                }
                _ => {}
            }
        }
    }

    let actual: BTreeMap<(MachineId, AttemptId), Demand> = scheduler
        .quarantines()
        .map(|q| ((q.machine.clone(), q.attempt), q.demand))
        .collect();
    if actual != expected {
        return Err(format!(
            "Quarantine oracle mismatch: expected {expected:?}, scheduler had {actual:?}."
        ));
    }
    for ((machine, attempt), demand) in &expected {
        match scheduler
            .reservations()
            .find(|r| &r.machine == machine && r.attempt == *attempt)
        {
            Some(reservation) if reservation.demand == *demand => {}
            Some(reservation) => {
                return Err(format!(
                    "Quarantine ({machine}, {attempt}) holds reservation {:?}, expected {demand:?}.",
                    reservation.demand
                ));
            }
            None => {
                return Err(format!(
                    "Quarantine ({machine}, {attempt}) is missing its charged reservation ({demand:?})."
                ));
            }
        }
    }
    Ok(())
}

/// B6: after cancel, failure, or lease expiry, any settled reservation is released or held by an
/// open quarantine, never abandoned.
pub fn no_abandoned_reservations(scheduler: &Scheduler) -> Checked {
    for reservation in scheduler.reservations() {
        let active_for_job = scheduler.job(reservation.attempt.job).is_some_and(|record| {
            matches!(
                &record.state,
                JobState::Leased { fence, .. }
                    | JobState::Running { fence, .. }
                    | JobState::NeedsConfirmation { fence, .. }
                    if *fence == reservation.attempt.fence
            )
        });
        if !active_for_job
            && !scheduler.is_attempt_quarantined(&reservation.machine, reservation.attempt)
            && matches!(reservation.phase, ReservationPhase::Pending { .. })
        {
            return Err(format!(
                "Pending reservation {} on {} was abandoned after its job moved on.",
                reservation.attempt, reservation.machine
            ));
        }
    }
    Ok(())
}

/// Failure table: two reports about the current attempt are not results. The worker never
/// started the command, in any state the job can be in by the time that report arrives (leased,
/// running, or needing confirmation). Or the worker stopped an `Idempotent` attempt because its
/// own lease ran out. Either way the job is queued again.
pub fn unfinished_attempt_runs_again(before: &Scheduler, ran: &Ran, after: &Scheduler) -> Checked {
    let Event::Finished { attempt, exit, .. } = &ran.event else {
        return Ok(());
    };
    let Some(record) = before.job(attempt.job) else {
        return Ok(());
    };
    let current = match &record.state {
        JobState::Leased { fence, .. }
        | JobState::Running { fence, .. }
        | JobState::NeedsConfirmation { fence, .. } => *fence == attempt.fence,
        _ => false,
    };
    let unfinished = match exit {
        ExitStatus::NotStarted => true,
        ExitStatus::LeaseLost => {
            record.spec.retry == RetryClass::Idempotent && matches!(record.state, JobState::Running { .. })
        }
        _ => false,
    };
    if !current || !unfinished {
        return Ok(());
    }
    match after.job(attempt.job).map(|record| &record.state) {
        Some(JobState::Queued { .. }) => Ok(()),
        state => Err(format!(
            "{attempt} reported {exit:?} from {:?}, and the job ended up {state:?} instead of queued again.",
            record.state
        )),
    }
}

/// Stop orders: a machine is ordered to stop only attempts that hold a reservation there and
/// that their job has moved on from. It is never ordered to stop the attempt its job runs, waits
/// to confirm, or took its result from. Every stop a step asks for stays ordered while the
/// attempt's reservation lasts.
pub fn stops_follow_state(ran: &Ran, after: &Scheduler) -> Checked {
    let reserved = |machine: &MachineId, attempt: AttemptId| {
        after
            .reservations()
            .any(|reservation| &reservation.machine == machine && reservation.attempt == attempt)
    };
    for machine in after.config().machines.keys() {
        for attempt in after.stops(machine) {
            if !reserved(machine, attempt) {
                return Err(format!(
                    "{machine} was ordered to stop {attempt}, which holds no reservation there."
                ));
            }
            let kept = after.job(attempt.job).map(|record| match &record.state {
                JobState::Leased { fence, .. }
                | JobState::Running { fence, .. }
                | JobState::NeedsConfirmation { fence, .. }
                | JobState::Succeeded { fence }
                | JobState::Failed { fence, .. }
                | JobState::RanNoResult { fence } => *fence == attempt.fence,
                JobState::Queued { .. } | JobState::Cancelled => false,
            });
            if kept == Some(true) {
                return Err(format!(
                    "{machine} was ordered to stop {attempt}, which its job still counts on."
                ));
            }
        }
    }
    for effect in &ran.effects {
        if let Effect::StopAttempt { attempt, machine } = effect
            && reserved(machine, *attempt)
            && !after.stops(machine).contains(attempt)
        {
            return Err(format!(
                "The step asked {machine} to stop {attempt}, and no stop order lists it."
            ));
        }
    }
    Ok(())
}

/// Invariant 6, second half: after a machine reports, it holds no live reservation for an
/// attempt the report no longer lists, unless that attempt has an open quarantine.
pub fn settled_on_report(ran: &Ran, after: &Scheduler) -> Checked {
    let Event::Observe(machine, observation) = &ran.event else {
        return Ok(());
    };
    match after.reservations().find(|reservation| {
        &reservation.machine == machine
            && reservation.phase == ReservationPhase::Live
            && !observation.live.contains(&reservation.attempt)
            && !after.is_attempt_quarantined(machine, reservation.attempt)
    }) {
        Some(stuck) => Err(format!(
            "{machine} reported without {}, and its reservation stayed without an open quarantine.",
            stuck.attempt
        )),
        None => Ok(()),
    }
}

/// Invariant 6: each job has at most one accepted result over the whole run.
pub fn one_result_per_job(trace: &[Ran]) -> Checked {
    let mut accepted: BTreeMap<JobId, AttemptId> = BTreeMap::new();
    for effect in trace.iter().flat_map(|ran| &ran.effects) {
        if let Effect::ResultAccepted { attempt, .. } = effect
            && let Some(first) = accepted.insert(attempt.job, *attempt)
        {
            return Err(format!(
                "Job {} had results accepted from {first} and from {attempt}.",
                attempt.job
            ));
        }
    }
    Ok(())
}

/// Invariant 7: an `AtMostOnce` job gets another attempt only when its last started attempt is
/// known not to have run: the worker reported `NotStarted`, or a person resolved it as not run.
/// A job with an accepted result never gets another attempt.
pub fn at_most_once_never_repeats(trace: &[Ran], retry: impl Fn(JobId) -> Option<RetryClass>) -> Checked {
    let mut started: BTreeMap<JobId, AttemptId> = BTreeMap::new();
    let mut done: BTreeSet<JobId> = BTreeSet::new();
    for ran in trace {
        match &ran.event {
            Event::Finished {
                attempt,
                exit: ExitStatus::NotStarted,
                ..
            } if started.get(&attempt.job) == Some(attempt) => {
                started.remove(&attempt.job);
            }
            Event::Resolve { job, ran: false } => {
                started.remove(job);
            }
            _ => {}
        }
        for effect in &ran.effects {
            match effect {
                Effect::StartAccepted { attempt, .. } => {
                    started.insert(attempt.job, *attempt);
                }
                Effect::ResultAccepted { attempt, .. } => {
                    done.insert(attempt.job);
                }
                Effect::Assign { attempt, .. } if retry(attempt.job) == Some(RetryClass::AtMostOnce) => {
                    if let Some(earlier) = started.get(&attempt.job) {
                        return Err(format!("{attempt} was assigned while {earlier} may have run."));
                    }
                    if done.contains(&attempt.job) {
                        return Err(format!("{attempt} was assigned after the job had a result."));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Invariant 5: no accepted job disappears.
pub fn no_job_lost(trace: &[Ran], scheduler: &Scheduler) -> Checked {
    for effect in trace.iter().flat_map(|ran| &ran.effects) {
        if let Effect::Accepted { job, .. } = effect
            && scheduler.job(*job).is_none()
        {
            return Err(format!("Job {job} was accepted and is gone."));
        }
    }
    Ok(())
}

/// Invariant 5: the same timestamped events in a fresh scheduler give an equal state and equal
/// effects, and the state survives a JSON round trip exactly.
pub fn replays_to(config: &Config, trace: &[Ran], scheduler: &Scheduler) -> Checked {
    let mut fresh = Scheduler::new(config.clone());
    for ran in trace {
        if fresh.apply(ran.now, ran.event.clone()) != ran.effects {
            return Err(format!(
                "Replaying {:?} at {:?} gave other effects.",
                ran.event, ran.now
            ));
        }
    }
    if fresh != *scheduler {
        return Err("Replaying the event list gave a different state.".to_owned());
    }
    if fresh.quarantines().collect::<Vec<_>>() != scheduler.quarantines().collect::<Vec<_>>() {
        return Err("Replaying the event list gave different open quarantines.".to_owned());
    }
    let json = serde_json::to_string(scheduler).map_err(|error| format!("The state did not serialize: {error}"))?;
    let back: Scheduler = serde_json::from_str(&json).map_err(|error| format!("The state did not parse: {error}"))?;
    if back != *scheduler {
        return Err("The state changed in a JSON round trip.".to_owned());
    }
    Ok(())
}

/// Invariant 8, right after a `Tick` at `now`: every job still queued fits on no machine, given
/// the reservations and the holds of the aged jobs ahead of it in the queue. An aged job holds
/// only its own demand, on the machine it would get in an empty fleet.
pub fn progress(scheduler: &Scheduler, now: Timestamp) -> Checked {
    let view = scheduler.view();
    let policy = view.policy;
    let mut ahead = view.clone();
    for id in scheduler.queue(now) {
        let record = scheduler.job(id).ok_or("The queue lists an unknown job.")?;
        let request = record.request();
        if let Some(machine) = place(&request, &ahead, now).choice {
            return Err(format!("Job {id} fits on {machine} and stayed queued after the tick."));
        }
        if let JobState::Queued { since, .. } = record.state
            && policy.is_aged(since, now)
            && let Some(best) = place(&request, &view.without_fleet_work(), now).choice
            && let Some(held) = ahead.machines.get_mut(&best)
        {
            held.claims.push(Claim::Hold {
                job: id,
                demand: request.demand(),
            });
        }
    }
    Ok(())
}

/// Invariant 10 and every placement rule, for each decision the scheduler kept.
pub fn kept_decisions(scheduler: &Scheduler) -> Checked {
    for record in scheduler.jobs() {
        for kept in record.placements.values().chain(&record.waiting) {
            decision(kept)?;
        }
    }
    Ok(())
}

/// Invariant 8, liveness: the job was assigned at or before `deadline`.
pub fn served_by(trace: &[Ran], job: JobId, deadline: Timestamp) -> Checked {
    let served = trace.iter().any(|ran| {
        ran.now <= deadline
            && ran
                .effects
                .iter()
                .any(|effect| matches!(effect, Effect::Assign { attempt, .. } if attempt.job == job))
    });
    if served {
        Ok(())
    } else {
        Err(format!("Job {job} was still waiting at {deadline:?}."))
    }
}
