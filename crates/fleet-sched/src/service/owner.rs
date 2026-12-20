//! The one thread that owns the [`Scheduler`].
//!
//! Every change goes through [`Owner::apply`]: the thread stamps the event, appends it to the
//! event log, commits, and only then applies it. Reads run on the same thread, so they never see
//! a half-applied event. After each change the thread bumps a version that long polls wait on.

use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::{mpsc, oneshot, watch};

use crate::core::{AttemptId, CleanupOutcome, Effect, Event, JobState, Scheduler, Timestamp};

use super::log::EventLog;

type Read = Box<dyn FnOnce(&Scheduler, Timestamp) + Send>;

enum Command {
    Apply {
        event: Box<Event>,
        reply: oneshot::Sender<anyhow::Result<Applied>>,
    },
    /// A timer tick. It is logged and applied only when a job could change on a tick.
    Tick,
    Read(Read),
}

/// What applying one event did.
#[derive(Debug)]
pub struct Applied {
    /// The time the event was stamped with.
    pub at: Timestamp,
    /// What the scheduler asked for.
    pub effects: Vec<Effect>,
}

/// A handle to the owner thread.
#[derive(Debug, Clone)]
pub struct Owner {
    commands: mpsc::Sender<Command>,
    version: watch::Receiver<u64>,
}

impl Owner {
    /// Rebuilds the scheduler from the log, records a restart, and starts the owner thread.
    ///
    /// # Errors
    ///
    /// Fails when the log cannot be read or the restart cannot be recorded.
    pub fn start(mut scheduler: Scheduler, mut log: EventLog) -> anyhow::Result<Owner> {
        let mut clock = Clock::default();
        let history = log.read_all()?;
        validate_history(&history)?;
        let replayed = history.len();
        for (at, event) in history {
            clock.last = clock.last.max(at.0);
            scheduler.apply_replayed(at, event);
        }
        let at = clock.now();
        log.append(at, &Event::Restarted)?;
        scheduler.apply(at, Event::Restarted);
        scheduler.refresh_waiting(at);
        tracing::info!(replayed, "rebuilt the scheduler from the event log");

        let (commands, mut receiver) = mpsc::channel::<Command>(256);
        let (version_sender, version) = watch::channel(0_u64);
        std::thread::Builder::new()
            .name("fleet-scheduler".into())
            .spawn(move || {
                let mut state = State { scheduler, log, clock };
                while let Some(command) = receiver.blocking_recv() {
                    match command {
                        Command::Apply { event, reply } => {
                            let result = state.apply(*event);
                            if result.is_ok() {
                                version_sender.send_modify(|version| *version += 1);
                            }
                            // The caller may have gone away. The event is applied either way.
                            let _ = reply.send(result);
                        }
                        Command::Tick => {
                            if state.tick_needed() {
                                match state.apply(Event::Tick) {
                                    Ok(_) => version_sender.send_modify(|version| *version += 1),
                                    Err(error) => tracing::error!(%error, "could not record a tick"),
                                }
                            }
                        }
                        Command::Read(read) => read(&state.scheduler, state.clock.now()),
                    }
                }
            })?;
        Ok(Owner { commands, version })
    }

    /// Logs and applies one event.
    ///
    /// # Errors
    ///
    /// Fails when the event could not be written to the log. The scheduler is unchanged then.
    pub async fn apply(&self, event: Event) -> anyhow::Result<Applied> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Apply {
                event: Box::new(event),
                reply,
            })
            .await
            .map_err(|_| anyhow::anyhow!("The scheduler thread has stopped."))?;
        answer
            .await
            .map_err(|_| anyhow::anyhow!("The scheduler thread has stopped."))?
    }

    /// Asks for a tick. The owner applies it only when a job could change.
    pub async fn tick(&self) {
        // A full queue means ticks are already waiting, so dropping this one loses nothing.
        let _ = self.commands.try_send(Command::Tick);
    }

    /// Runs `read` on the owner thread with the scheduler and the current time.
    ///
    /// # Errors
    ///
    /// Fails when the owner thread has stopped.
    pub async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Scheduler, Timestamp) -> T + Send + 'static,
    ) -> anyhow::Result<T> {
        let (reply, answer) = oneshot::channel();
        let read: Read = Box::new(move |scheduler, now| {
            // The caller may have gone away. Nothing changed, so that is fine.
            let _ = reply.send(read(scheduler, now));
        });
        self.commands
            .send(Command::Read(read))
            .await
            .map_err(|_| anyhow::anyhow!("The scheduler thread has stopped."))?;
        answer
            .await
            .map_err(|_| anyhow::anyhow!("The scheduler thread has stopped."))
    }

    /// A receiver that changes after every applied event.
    #[must_use]
    pub fn version(&self) -> watch::Receiver<u64> {
        self.version.clone()
    }
}

struct State {
    scheduler: Scheduler,
    log: EventLog,
    clock: Clock,
}

impl State {
    /// Logs, commits and applies `event`.
    ///
    /// Live ticks are recorded as concrete [`Event::Expire`] and [`Event::Assigned`] events rather
    /// than raw `Event::Tick`, so replay never re-runs placement against a changed configuration.
    /// A failed-cleanup [`Event::Finished`] that opens a quarantine commits [`Event::OpenQuarantine`]
    /// in the same SQLite transaction so quarantine identity is durable and config-independent.
    fn apply(&mut self, event: Event) -> anyhow::Result<Applied> {
        let at = self.clock.now();
        if event == Event::Tick {
            let effects = self.apply_tick(at)?;
            return Ok(Applied { at, effects });
        }
        let follow_with_tick = matches!(
            event,
            Event::Submit(_)
                | Event::Finished { .. }
                | Event::Cancel(_)
                | Event::Resolve { .. }
                | Event::ClearQuarantine { .. }
        );
        let mut batch = vec![(at, event.clone())];
        if let Event::Finished {
            attempt,
            cleanup: CleanupOutcome::Failed { reason },
            ..
        } = &event
            && let Some(assignment) = self.scheduler.assignment(*attempt)
            && !self
                .scheduler
                .is_attempt_quarantined(&assignment.machine, *attempt)
        {
            batch.push((
                at,
                Event::OpenQuarantine {
                    machine: assignment.machine.clone(),
                    attempt: *attempt,
                    demand: assignment.demand,
                    reason: reason.clone(),
                },
            ));
        }
        self.log.append_batch(&batch)?;
        let mut effects = Vec::new();
        for (event_at, committed) in batch {
            effects.extend(self.scheduler.apply(event_at, committed));
        }
        let released = effects.iter().any(|effect| matches!(effect, Effect::Released { .. }));
        if (follow_with_tick || released) && self.tick_needed() {
            let tick_at = self.clock.now();
            effects.extend(self.apply_tick(tick_at)?);
        }
        Ok(Applied { at, effects })
    }

    fn apply_tick(&mut self, at: Timestamp) -> anyhow::Result<Vec<Effect>> {
        let planned = self.scheduler.plan_tick(at);
        let mut effects = Vec::new();
        if !planned.is_empty() {
            let batch: Vec<(Timestamp, Event)> = planned.iter().cloned().map(|event| (at, event)).collect();
            self.log.append_batch(&batch)?;
            for event in planned {
                effects.extend(self.scheduler.apply(at, event));
            }
        }
        self.scheduler.refresh_waiting(at);
        Ok(effects)
    }

    /// Whether a tick could change anything: a job waits, is assigned or is running.
    fn tick_needed(&self) -> bool {
        self.scheduler.jobs().any(|record| {
            matches!(
                record.state,
                JobState::Queued { .. } | JobState::Leased { .. } | JobState::Running { .. }
            )
        })
    }
}

/// Rejects at startup any event log whose quarantine events cannot be interpreted cleanly rather
/// than guessing machine identity from the current configuration.
pub(crate) fn validate_history(history: &[(Timestamp, Event)]) -> anyhow::Result<()> {
    let mut opened: BTreeSet<AttemptId> = BTreeSet::new();
    let mut clean_reconciled: BTreeSet<AttemptId> = BTreeSet::new();
    for (index, (_, event)) in history.iter().enumerate() {
        let entry = index + 1;
        match event {
            Event::OpenQuarantine {
                machine,
                attempt,
                reason,
                ..
            } => {
                if machine.0.trim().is_empty() {
                    anyhow::bail!(
                        "Event log entry {entry} has an open-quarantine event with an empty machine identifier."
                    );
                }
                if attempt.job.0 == 0 || attempt.fence.0 == 0 {
                    anyhow::bail!(
                        "Event log entry {entry} has an open-quarantine event with invalid attempt {attempt}."
                    );
                }
                if reason.trim().is_empty() {
                    anyhow::bail!(
                        "Event log entry {entry} has an open-quarantine event for ({machine}, {attempt}) with an empty reason."
                    );
                }
                opened.insert(*attempt);
            }
            Event::ClearQuarantine {
                machine,
                attempt,
                operator,
            } => {
                if machine.0.trim().is_empty() {
                    anyhow::bail!(
                        "Event log entry {entry} has a clear-quarantine event with an empty machine identifier."
                    );
                }
                if attempt.job.0 == 0 || attempt.fence.0 == 0 {
                    anyhow::bail!(
                        "Event log entry {entry} has a clear-quarantine event with invalid attempt {attempt}."
                    );
                }
                if operator.0.trim().is_empty() {
                    anyhow::bail!(
                        "Event log entry {entry} has a clear-quarantine event for ({machine}, {attempt}) with an empty operator credential name."
                    );
                }
            }
            Event::Finished {
                attempt,
                cleanup: CleanupOutcome::Clean,
                ..
            } => {
                clean_reconciled.insert(*attempt);
            }
            Event::Finished {
                attempt,
                cleanup: CleanupOutcome::Failed { .. },
                ..
            } => {
                let followed_by_open = matches!(
                    history.get(index + 1),
                    Some((_, Event::OpenQuarantine { attempt: next_attempt, .. })) if next_attempt == attempt
                );
                if !followed_by_open && !opened.contains(attempt) && !clean_reconciled.contains(attempt) {
                    anyhow::bail!(
                        "Event log entry {entry} records failed cleanup for attempt {attempt} without an explicit open-quarantine event; refusing to guess quarantine identity from the current configuration."
                    );
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// The scheduler's wall clock in milliseconds. It never goes backwards, so the log stays in time
/// order when the system clock is set back.
#[derive(Debug, Default)]
struct Clock {
    last: u64,
}

impl Clock {
    fn now(&mut self) -> Timestamp {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX));
        self.last = self.last.max(wall);
        Timestamp(self.last)
    }
}
