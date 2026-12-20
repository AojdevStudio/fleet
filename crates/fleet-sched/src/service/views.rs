//! Read-only views of the scheduler for the API: job summaries, explanations and capacity.

use std::collections::BTreeSet;

use crate::api::{self, Explanation, JobView, MachineCapacity};
use crate::core::{
    AttemptId, Claim, ClassName, ClassSpec, Demand, DurationMs, ExitStatus, JobId, JobRecord, JobRequest, JobSpec,
    JobState, MachineId, MilliCores, Needs, Principal, Priority, RetryClass, Scheduler, Scope, Split, Submitter,
    Timestamp, Verdict, place,
};

/// One job as the client sees it.
#[must_use]
pub fn job(record: &JobRecord) -> JobView {
    let attempt = (record.last_fence.0 > 0).then_some(AttemptId {
        job: record.id,
        fence: record.last_fence,
    });
    let machine = match &record.state {
        JobState::Leased { machine, .. }
        | JobState::Running { machine, .. }
        | JobState::NeedsConfirmation { machine, .. } => Some(machine.clone()),
        JobState::Succeeded { fence } | JobState::Failed { fence, .. } | JobState::RanNoResult { fence } => record
            .assigned_machines
            .get(fence)
            .cloned()
            .or_else(|| {
                record
                    .placements
                    .get(fence)
                    .and_then(|decision| decision.choice.clone())
            }),
        JobState::Queued { .. } | JobState::Cancelled => None,
    };
    JobView {
        id: record.id,
        spec: record.spec.clone(),
        submitted: record.submitted,
        summary: summary(record, machine.as_ref()),
        done: record.state.is_final(),
        exit_code: api::exit_code(&record.state),
        state: record.state.clone(),
        attempt,
        machine,
    }
}

fn summary(record: &JobRecord, machine: Option<&MachineId>) -> String {
    let id = record.id;
    let on = machine.map_or_else(String::new, |machine| format!(" on {machine}"));
    match &record.state {
        JobState::Queued { reason, .. } => format!("Queued. {reason}"),
        JobState::Leased { fence, .. } => {
            format!("Assigned{on} as attempt {id}.{fence}. The worker is preparing the source.")
        }
        JobState::Running { fence, .. } => format!("Running{on} as attempt {id}.{fence}."),
        JobState::Succeeded { .. } => format!("Succeeded{on}."),
        JobState::Failed { exit, .. } => match exit {
            ExitStatus::Code(code) => format!("Failed{on} with exit code {code}."),
            ExitStatus::Signal(signal) => format!("Ended{on} by signal {signal}."),
            ExitStatus::SourceUnavailable => format!(
                "The worker{on} could not get the source. Run the job again with a complete bundle, which fleet run does on its own."
            ),
            ExitStatus::SourceMismatch => format!(
                "The files checked out{on} did not match the snapshot, so the command never ran. The job's log names the paths."
            ),
            ExitStatus::NotStarted => format!("The worker{on} did not start the job."),
            ExitStatus::LeaseLost => format!("The worker{on} stopped the job when its lease ran out."),
        },
        JobState::RanNoResult { fence } => {
            format!("A person stated that attempt {id}.{fence} ran. Its result never arrived.")
        }
        JobState::Cancelled => "Cancelled.".to_owned(),
        JobState::NeedsConfirmation { fence, .. } => format!(
            "Attempt {id}.{fence}{on} lost its lease, and Fleet does not know whether it ran. Run fleet resolve {id} --ran or --did-not-run."
        ),
    }
}

/// The newest decision about a job, one line per machine.
#[must_use]
pub fn explain(scheduler: &Scheduler, id: JobId) -> Option<Explanation> {
    let record = scheduler.job(id)?;
    let Some(decision) = scheduler.explain(id).cloned() else {
        return Some(Explanation {
            job: id,
            decision: None,
            lines: vec![format!("Job {id} has not been placed yet.")],
            replay_matches: None,
        });
    };
    let mut lines: Vec<String> = decision
        .verdicts
        .iter()
        .map(|(machine, verdict)| match verdict {
            Verdict::Eligible(fit) => {
                let chosen = if decision.choice.as_ref() == Some(machine) {
                    "Chosen."
                } else {
                    "Not chosen."
                };
                format!(
                    "{machine}: passed every check. {chosen} Estimate {:.1} s. {} and {} free after this job. {} capabilities it does not need.",
                    seconds(fit.estimate),
                    fit.free_cpu,
                    fit.free_memory,
                    fit.unneeded_capabilities
                )
            }
            Verdict::Excluded(exclusion) => format!("{machine}: excluded. {exclusion}"),
        })
        .collect();
    lines.push(match (&decision.choice, &record.state) {
        (Some(machine), _) => format!("Fleet chose {machine}."),
        (None, JobState::Queued { reason, .. }) => format!("No machine passed. The job waits. {reason}"),
        (None, _) => "No machine passed.".to_owned(),
    });
    let replay_matches = Some(decision.replay() == decision);
    Some(Explanation {
        job: id,
        decision: Some(decision),
        lines,
        replay_matches,
    })
}

fn seconds(duration: DurationMs) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a display value, exact to the millisecond below 2^52"
    )]
    let millis = duration.0 as f64;
    millis / 1000.0
}

/// Every machine's capacity now. It asks `place` about a job with no demand, so the fresh,
/// health and fit checks are the same ones placement uses. Any quarantined machine that is no
/// longer in the current configuration is also included so operators can see and clear its
/// quarantine.
#[must_use]
pub fn capacity(scheduler: &Scheduler, now: Timestamp) -> Vec<MachineCapacity> {
    let view = scheduler.view();
    let policy = view.policy;
    let mut entries: Vec<MachineCapacity> = view
        .machines
        .iter()
        .map(|(id, machine)| {
            let spec = &machine.spec;
            let age = machine.observation.as_ref().map(|stamped| now.since(stamped.at));
            let reservations: Vec<AttemptId> = machine
                .claims
                .iter()
                .filter_map(|claim| match claim {
                    Claim::Reservation(reservation) => Some(reservation.attempt),
                    Claim::Hold { .. } => None,
                })
                .collect();
            let mut entry = MachineCapacity {
                machine: id.clone(),
                configured: true,
                trust: Some(spec.trust),
                placement: Some(spec.placement),
                quarantines: machine.quarantines.clone(),
                fresh: age.is_some_and(|age| age < policy.stale_after),
                age,
                ready: false,
                problem: None,
                free_cpu: None,
                free_memory: None,
                cores: spec.cores,
                reserved: machine.claimed(),
                reservations,
                observation: machine.observation.as_ref().map(|stamped| stamped.value.clone()),
            };
            let class = match &spec.allowed.classes {
                Scope::Any => ClassName::from("capacity"),
                Scope::Only(classes) => match classes.first() {
                    Some(class) => class.clone(),
                    None => {
                        entry.problem = Some("The machine takes no classes.".to_owned());
                        return entry;
                    }
                },
            };
            let project = match &spec.allowed.projects {
                Scope::Any => None,
                Scope::Only(projects) => projects.first().cloned(),
            };
            let probe = JobRequest {
                id: JobId(0),
                spec: JobSpec {
                    key: "capacity".into(),
                    class,
                    trust: spec.trust,
                    command: Vec::new(),
                    source: None,
                    project,
                    submitter: Submitter {
                        who: Principal::from("capacity"),
                        machine: id.clone(),
                    },
                    retry: RetryClass::Idempotent,
                    priority: Priority(0),
                    demand_override: Some(Demand::default()),
                    artifacts: Vec::new(),
                },
                class: ClassSpec {
                    demand: Demand::default(),
                    needs: Needs {
                        os: Scope::Any,
                        arch: Scope::Any,
                        gpu: None,
                        capabilities: BTreeSet::new(),
                    },
                    retry: RetryClass::Idempotent,
                    probe: None,
                    split: Split::Whole,
                    baseline: DurationMs(0),
                },
            };
            match place(&probe, &view, now).verdicts.get(id) {
                Some(Verdict::Eligible(fit)) => {
                    entry.ready = true;
                    entry.free_cpu = Some(fit.free_cpu);
                    entry.free_memory = Some(fit.free_memory);
                }
                Some(Verdict::Excluded(exclusion)) => entry.problem = Some(exclusion.to_string()),
                None => entry.problem = Some("The machine is not in the fleet view.".to_owned()),
            }
            entry
        })
        .collect();

    let unknown_quarantined: BTreeSet<MachineId> = scheduler
        .quarantines()
        .map(|q| q.machine.clone())
        .filter(|id| !view.machines.contains_key(id))
        .collect();
    for id in unknown_quarantined {
        entries.push(unknown_machine_capacity(&id, scheduler));
    }
    entries
}

/// Capacity summary for a machine that is not in the current configuration (for example, one
/// removed from configuration while holding an open quarantine, or right after its last
/// quarantine was cleared).
#[must_use]
pub fn unknown_machine_capacity(id: &MachineId, scheduler: &Scheduler) -> MachineCapacity {
    let quarantines: Vec<_> = scheduler.quarantines_for(id).cloned().collect();
    let reservations: Vec<AttemptId> = scheduler
        .reservations()
        .filter(|reservation| &reservation.machine == id)
        .map(|reservation| reservation.attempt)
        .collect();
    let reserved = scheduler
        .reservations()
        .filter(|reservation| &reservation.machine == id)
        .map(|reservation| reservation.demand)
        .fold(Demand::default(), |sum, demand| sum + demand);
    let problem = match quarantines.first() {
        Some(first) => format!(
            "The machine is not in the current configuration (unknown machine) and is quarantined after failed cleanup of attempt {}: {}",
            first.attempt, first.reason
        ),
        None => "The machine is not in the current configuration (unknown machine).".to_owned(),
    };
    MachineCapacity {
        machine: id.clone(),
        configured: false,
        trust: None,
        placement: None,
        quarantines,
        fresh: false,
        age: None,
        ready: false,
        problem: Some(problem),
        free_cpu: None,
        free_memory: None,
        cores: MilliCores(0),
        reserved,
        reservations,
        observation: None,
    }
}
