//! Deterministic replay with a virtual clock starting at zero.
//! Times are milliseconds, CPU is in millicores and memory and disk are in MiB.
//! Workers observe, heartbeat and place on a fixed period. Arrivals, changes in outside
//! demand and completions take effect at their own timestamps, even between ticks.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::core::{
    Admission, AttemptId, ClassName, ClassTable, CleanupOutcome, Config, Demand, DurationMs, Effect, Event, ExitStatus,
    HostBudget, HostId, IdempotencyKey, Interval, JobId, JobSpec, LoadPerCore, MachineId, MachineSpec, Mib, MilliCores,
    Observation, Policy, Pressure, Principal, Priority, ProjectName, Scheduler, Submitter, Timestamp, TrustClass,
    Usage, Verdict, Volume,
};

/// Machine and class tables shared by both policies.
#[derive(Debug, Deserialize)]
pub struct Setup {
    pub period: Interval,
    pub policy: Policy,
    pub classes: ClassTable,
    #[serde(default)]
    pub hosts: BTreeMap<HostId, HostBudget>,
    pub machines: Vec<Machine>,
}

/// Fixed capacity that a real worker would read at observation time.
#[derive(Debug, Deserialize)]
pub struct Machine {
    #[serde(flatten)]
    pub spec: MachineSpec,
    pub memory: Mib,
    pub disk_free: BTreeMap<Volume, Mib>,
}

/// The observation window includes idle time through the requested end and extends if jobs run longer.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trace {
    pub until: Option<Timestamp>,
    pub jobs: Vec<Arrival>,
    #[serde(default)]
    pub outside: Vec<Outside>,
}

/// One step in a machine's outside demand. It holds until the next step.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outside {
    pub at: Timestamp,
    pub machine: MachineId,
    pub usage: Usage,
}

/// The class supplies hardware needs. Only the worker sees actual usage and reference duration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arrival {
    pub id: IdempotencyKey,
    pub at: Timestamp,
    pub origin: MachineId,
    pub class: ClassName,
    pub trust: TrustClass,
    pub project: Option<ProjectName>,
    pub duration: DurationMs,
    pub actual: Demand,
    pub reserve: Option<Demand>,
    #[serde(default)]
    pub priority: Priority,
}

/// Estimates for the same work under both policies.
#[derive(Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct Comparison {
    pub model: &'static str,
    pub as_happened: Report,
    pub fleet: Report,
}

/// Throughput includes idle time in the observation window.
#[derive(Debug, Serialize)]
pub struct Report {
    pub elapsed: DurationMs,
    /// Time from trace zero until the last job finished, excluding any trailing observation window.
    pub last_finish: Timestamp,
    pub jobs_per_hour: f64,
    pub wait: Times,
    pub completion: Times,
    pub moved: usize,
    pub machines: BTreeMap<MachineId, MachineStats>,
    pub jobs: Vec<Completed>,
}

/// Completion is time since arrival, including the wait. P95 uses nearest rank.
#[derive(Debug, Serialize)]
pub struct Times {
    pub median: f64,
    pub p95: DurationMs,
    pub longest: DurationMs,
}

impl Times {
    fn summarize(mut times: Vec<DurationMs>) -> Self {
        times.sort_unstable();
        let n = times.len();
        Self {
            median: (times[(n - 1) / 2].0 as f64 + times[n / 2].0 as f64) / 2.0,
            p95: times[(n * 95).div_ceil(100) - 1],
            longest: times[n - 1],
        }
    }
}

/// The scheduler's verdicts at assignment explain the destination. Direct starts have none.
#[derive(Debug, Serialize)]
pub struct Completed {
    pub id: IdempotencyKey,
    pub origin: MachineId,
    pub machine: MachineId,
    pub at: Timestamp,
    pub start: Timestamp,
    pub end: Timestamp,
    pub verdicts: BTreeMap<MachineId, Verdict>,
}

/// Total demand includes outside work. Peaks need not occur together.
#[derive(Debug, Serialize)]
pub struct MachineStats {
    pub cpu: Resource,
    pub memory: Resource,
}

/// Mean demand is weighted by the time each demand persisted.
#[derive(Debug, Default, Serialize)]
pub struct Resource {
    pub capacity: u64,
    pub peak: u64,
    pub mean: f64,
    pub over_minutes: f64,
}

impl Resource {
    fn record(&mut self, demand: u64, ms: u64) {
        self.peak = self.peak.max(demand);
        self.mean += demand as f64 * ms as f64;
        if demand > self.capacity {
            self.over_minutes += ms as f64;
        }
    }

    fn normalize(&mut self, elapsed: u64) {
        self.mean /= elapsed as f64;
        self.over_minutes /= 60_000.0;
    }
}

/// Bad inputs and stalled queues fail the comparison instead of silently losing jobs.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Invalid replay input: {0}")]
    Invalid(String),
    #[error("No future capacity change can unblock job {0}. {1}")]
    Blocked(IdempotencyKey, String),
    #[error("Unexpected scheduler response: {0:?}")]
    Response(Vec<Effect>),
    #[error("The trace exceeds the clock range.")]
    Overflow,
}

struct Running<'a> {
    job: &'a Arrival,
    start: Timestamp,
    attempt: Option<AttemptId>,
    remaining: u128,
}

struct Worker<'a> {
    machine: &'a Machine,
    outside: Usage,
    running: Vec<Running<'a>>,
    stats: MachineStats,
}

// One reference millisecond is a billion work units. Speed is in thousandths.
const UNITS: u128 = 1_000_000_000;

impl<'a> Worker<'a> {
    fn demand(&self) -> (Usage, Usage) {
        let mut own = Usage::default();
        for run in &self.running {
            own.cpu = own.cpu + run.job.actual.cpu;
            own.memory = own.memory + run.job.actual.memory;
        }
        (
            own,
            Usage {
                cpu: own.cpu + self.outside.cpu,
                memory: own.memory + self.outside.memory,
            },
        )
    }

    fn rate(&self) -> u128 {
        let spec = &self.machine.spec;
        let cores = u128::from(spec.cores.0);
        let full = u128::from(spec.speed.0.get()) * (UNITS / 1000);
        (full * cores).div_ceil(cores.max(u128::from(self.demand().1.cpu.0)))
    }

    fn observation(&self) -> Observation {
        let (own, total) = self.demand();
        let spec = &self.machine.spec;
        let busy = total.cpu.min(spec.cores);
        let share = u128::from(own.cpu.0) * u128::from(busy.0) / u128::from(total.cpu.0.max(1));
        let ratio = u128::from(total.cpu.0) * 1000 / u128::from(spec.cores.0);
        let mut disk_free = self.machine.disk_free.clone();
        if let Some(free) = disk_free.get_mut(&spec.work_volume) {
            for run in &self.running {
                *free = *free - run.job.actual.disk;
            }
        }
        Observation {
            load_per_core: LoadPerCore(u32::try_from(ratio).unwrap_or(u32::MAX)),
            busy,
            memory_total: self.machine.memory,
            memory_available: self.machine.memory - total.memory,
            swap_used: total.memory - self.machine.memory,
            pressure: if total.memory > self.machine.memory {
                Pressure::Critical
            } else {
                Pressure::Normal
            },
            disk_free,
            fleet_usage: Usage {
                cpu: MilliCores(u64::try_from(share).expect("share cannot exceed busy CPU")),
                memory: own.memory,
            },
            live: self.running.iter().filter_map(|run| run.attempt).collect(),
        }
    }

    fn start(&mut self, job: &'a Arrival, start: Timestamp, attempt: Option<AttemptId>) {
        self.running.push(Running {
            job,
            start,
            attempt,
            remaining: u128::from(job.duration.0) * UNITS,
        });
    }

    fn advance(
        &mut self,
        ms: u64,
        end: Timestamp,
        mut scheduler: Option<&mut Scheduler>,
        completed: &mut Vec<Completed>,
    ) -> Result<(), Error> {
        let total = self.demand().1;
        self.stats.cpu.record(total.cpu.0, ms);
        self.stats.memory.record(total.memory.0, ms);
        let progress = self.rate() * u128::from(ms);
        for run in &mut self.running {
            run.remaining = run.remaining.saturating_sub(progress);
        }
        for run in self.running.extract_if(.., |run| run.remaining == 0) {
            let mut verdicts = BTreeMap::new();
            if let (Some(core), Some(attempt)) = (scheduler.as_deref_mut(), run.attempt) {
                let effects = core.apply(
                    end,
                    Event::Finished {
                        attempt,
                        machine: self.machine.spec.id.clone(),
                        exit: ExitStatus::Code(0),
                        cleanup: CleanupOutcome::Clean,
                    },
                );
                if !matches!(effects.as_slice(), [Effect::ResultAccepted { .. }]) {
                    return Err(Error::Response(effects));
                }
                verdicts = core
                    .explain(attempt.job)
                    .expect("every assignment has a decision")
                    .verdicts
                    .clone();
            }
            completed.push(Completed {
                id: run.job.id.clone(),
                origin: run.job.origin.clone(),
                machine: self.machine.spec.id.clone(),
                at: run.job.at,
                start: run.start,
                end,
                verdicts,
            });
        }
        Ok(())
    }
}

/// Compare both policies using the same actual demands and fixed outside series.
///
/// # Errors
/// Returns an error for invalid input, a permanently blocked job or an unexpected worker response.
pub fn replay(setup: &Setup, trace: &Trace) -> Result<Comparison, Error> {
    let period = setup.period.0.get();
    if period >= setup.policy.lease.0 || setup.policy.stale_after.0 == 0 || setup.policy.start_within.0 == 0 {
        return Err(Error::Invalid(
            "Workers need time to start and a heartbeat period shorter than the lease.".into(),
        ));
    }
    let mut config = Config {
        policy: setup.policy,
        classes: setup.classes.clone(),
        hosts: setup.hosts.clone(),
        machines: BTreeMap::new(),
    };
    for machine in &setup.machines {
        let spec = &machine.spec;
        if spec.cores.0 == 0 || machine.memory.0 == 0 {
            return Err(Error::Invalid(format!("Machine {} needs CPU and memory.", spec.id)));
        }
        if config.machines.insert(spec.id.clone(), spec.clone()).is_some() {
            return Err(Error::Invalid(format!("Duplicate machine {}.", spec.id)));
        }
    }
    let mut ids = BTreeSet::new();
    if trace.jobs.is_empty() {
        return Err(Error::Invalid("The trace needs at least one job.".into()));
    }
    for job in &trace.jobs {
        if !ids.insert(&job.id)
            || job.duration.0 == 0
            || !config.machines.contains_key(&job.origin)
            || config.classes.get(&job.class).is_none()
        {
            return Err(Error::Invalid(format!(
                "Check the ID, duration, origin and class of {}.",
                job.id
            )));
        }
    }
    for change in &trace.outside {
        if !config.machines.contains_key(&change.machine) {
            return Err(Error::Invalid(format!("Unknown machine {}.", change.machine)));
        }
    }
    Ok(Comparison {
        model: concat!(
            "Each job progresses at machine speed times min(1, cores / total CPU demand). ",
            "Outside demand follows the clock. Memory affects admission only. ",
            "Load per core uses instantaneous demand. Times are ms, CPU is millicores and memory is MiB."
        ),
        as_happened: run(setup, trace, None)?,
        fleet: run(setup, trace, Some(Scheduler::new(config)))?,
    })
}

fn tick<'a>(
    now: Timestamp,
    workers: &mut BTreeMap<MachineId, Worker<'a>>,
    core: &mut Scheduler,
    queued: &mut BTreeMap<JobId, &'a Arrival>,
) -> Result<(), Error> {
    for (id, worker) in workers.iter() {
        let reading = worker.observation();
        for &attempt in &reading.live {
            let effects = core.apply(now, Event::Heartbeat(attempt));
            if !matches!(effects.as_slice(), [Effect::LeaseRenewed { .. }]) {
                return Err(Error::Response(effects));
            }
        }
        let effects = core.apply(now, Event::Observe(id.clone(), reading));
        if !effects.iter().all(|e| matches!(e, Effect::Released { .. })) {
            return Err(Error::Response(effects));
        }
    }
    for effect in core.apply(now, Event::Tick) {
        let Effect::Assign { attempt, machine, .. } = effect else {
            return Err(Error::Response(vec![effect]));
        };
        let effects = core.apply(now, Event::Started(attempt));
        if !matches!(effects.as_slice(), [Effect::StartAccepted { .. }]) {
            return Err(Error::Response(effects));
        }
        let job = queued.remove(&attempt.job).expect("assigned from queue");
        workers
            .get_mut(&machine)
            .expect("configured worker")
            .start(job, now, Some(attempt));
    }
    Ok(())
}

fn run(setup: &Setup, trace: &Trace, mut scheduler: Option<Scheduler>) -> Result<Report, Error> {
    let mut workers: BTreeMap<_, _> = setup
        .machines
        .iter()
        .map(|machine| {
            let stats = MachineStats {
                cpu: Resource {
                    capacity: machine.spec.cores.0,
                    ..Resource::default()
                },
                memory: Resource {
                    capacity: machine.memory.0,
                    ..Resource::default()
                },
            };
            (
                machine.spec.id.clone(),
                Worker {
                    machine,
                    outside: Usage::default(),
                    running: vec![],
                    stats,
                },
            )
        })
        .collect();
    let mut arrivals: Vec<_> = trace.jobs.iter().collect();
    arrivals.sort_by_key(|job| job.at);
    let mut arrivals = arrivals.into_iter().peekable();
    let mut changes: Vec<_> = trace.outside.iter().collect();
    changes.sort_by_key(|change| change.at);
    let until = trace
        .until
        .unwrap_or(Timestamp(0))
        .max(changes.last().map_or(Timestamp(0), |change| change.at));
    let mut changes = changes.into_iter().peekable();
    let mut queued = BTreeMap::new();
    let mut jobs = Vec::new();
    let mut now = Timestamp(0);
    let period = DurationMs(setup.period.0.get());
    let mut next_tick = now;
    loop {
        while let Some(change) = changes.next_if(|c| c.at == now) {
            workers.get_mut(&change.machine).expect("validated machine").outside = change.usage;
        }
        while let Some(job) = arrivals.next_if(|j| j.at == now) {
            if let Some(core) = &mut scheduler {
                let spec = JobSpec {
                    key: job.id.clone(),
                    class: job.class.clone(),
                    trust: job.trust,
                    command: vec![job.id.0.clone()],
                    source: None,
                    project: job.project.clone(),
                    submitter: Submitter {
                        who: Principal::from("replay"),
                        machine: job.origin.clone(),
                    },
                    priority: job.priority,
                    retry: setup.classes.0[&job.class].retry,
                    demand_override: job.reserve,
                    artifacts: vec![],
                };
                let effects = core.apply(now, Event::Submit(spec));
                let [
                    Effect::Accepted {
                        job: id,
                        admission: Admission::New,
                        ..
                    },
                ] = effects.as_slice()
                else {
                    return Err(Error::Response(effects));
                };
                queued.insert(*id, job);
            } else {
                workers
                    .get_mut(&job.origin)
                    .expect("validated origin")
                    .start(job, now, None);
            }
        }
        if let Some(core) = &mut scheduler
            && now == next_tick
        {
            tick(now, &mut workers, core, &mut queued)?;
            next_tick = now + period;
            if changes.peek().is_none()
                && workers.values().all(|w| w.running.is_empty())
                && let Some((id, job)) = queued.first_key_value()
            {
                let decision = core.explain(*id).expect("queued job was considered");
                let reason = decision
                    .closest()
                    .map(|(machine, why)| format!("{machine}: {why}"))
                    .unwrap_or_default();
                return Err(Error::Blocked(job.id.clone(), reason));
            }
        }
        if jobs.len() == trace.jobs.len() && now >= until {
            // The last completion may fall between observations. Release without extending the makespan.
            if let Some(core) = &mut scheduler
                && core.reservations().next().is_some()
            {
                tick(next_tick, &mut workers, core, &mut queued)?;
            }
            break;
        }
        let mut next = if scheduler.is_some() {
            next_tick
        } else {
            Timestamp(u64::MAX)
        };
        if let Some(job) = arrivals.peek() {
            next = next.min(job.at);
        }
        if let Some(change) = changes.peek() {
            next = next.min(change.at);
        }
        if now < until {
            next = next.min(until);
        }
        for worker in workers.values() {
            if let Some(remaining) = worker.running.iter().map(|r| r.remaining).min() {
                let delta = u64::try_from(remaining.div_ceil(worker.rate())).map_err(|_| Error::Overflow)?;
                next = next.min(now + DurationMs(delta));
            }
        }
        if next <= now {
            return Err(Error::Overflow);
        }
        for worker in workers.values_mut() {
            worker.advance(next.since(now).0, next, scheduler.as_mut(), &mut jobs)?;
        }
        now = next;
    }
    let machines = workers
        .into_iter()
        .map(|(id, mut w)| {
            w.stats.cpu.normalize(now.0);
            w.stats.memory.normalize(now.0);
            (id, w.stats)
        })
        .collect();
    Ok(Report {
        elapsed: DurationMs(now.0),
        last_finish: jobs.last().expect("nonempty trace").end,
        jobs_per_hour: jobs.len() as f64 * 3_600_000.0 / now.0 as f64,
        wait: Times::summarize(jobs.iter().map(|j| j.start.since(j.at)).collect()),
        completion: Times::summarize(jobs.iter().map(|j| j.end.since(j.at)).collect()),
        moved: jobs.iter().filter(|j| j.origin != j.machine).count(),
        machines,
        jobs,
    })
}
