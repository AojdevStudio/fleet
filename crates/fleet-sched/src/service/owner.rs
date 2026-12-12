//! The one thread that owns the [`Scheduler`].
//!
//! Every change goes through [`Owner::apply`]: the thread stamps the event, appends it to the
//! event log, commits, and only then applies it. Reads run on the same thread, so they never see
//! a half-applied event. After each change the thread bumps a version that long polls wait on.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::{mpsc, oneshot, watch};

use crate::core::{AttemptId, Effect, Event, JobState, MachineId, Scheduler, Timestamp};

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

/// Stop orders waiting for each machine's worker.
pub type StopOrders = Arc<Mutex<BTreeMap<MachineId, BTreeSet<AttemptId>>>>;

/// A handle to the owner thread.
#[derive(Debug, Clone)]
pub struct Owner {
    commands: mpsc::Sender<Command>,
    version: watch::Receiver<u64>,
    stops: StopOrders,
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
        let replayed = history.len();
        for (at, event) in history {
            clock.last = clock.last.max(at.0);
            scheduler.apply(at, event);
        }
        let at = clock.now();
        log.append(at, &Event::Restarted)?;
        scheduler.apply(at, Event::Restarted);
        tracing::info!(replayed, "rebuilt the scheduler from the event log");

        let (commands, mut receiver) = mpsc::channel::<Command>(256);
        let (version_sender, version) = watch::channel(0_u64);
        let stops = StopOrders::default();
        let thread_stops = Arc::clone(&stops);
        std::thread::Builder::new()
            .name("fleet-scheduler".into())
            .spawn(move || {
                let mut state = State {
                    scheduler,
                    log,
                    clock,
                    stops: thread_stops,
                };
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
        Ok(Owner {
            commands,
            version,
            stops,
        })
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

    /// Takes the stop orders waiting for `machine`.
    #[must_use]
    pub fn take_stops(&self, machine: &MachineId) -> BTreeSet<AttemptId> {
        self.stops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(machine)
            .unwrap_or_default()
    }
}

struct State {
    scheduler: Scheduler,
    log: EventLog,
    clock: Clock,
    stops: StopOrders,
}

impl State {
    /// Logs, commits and applies `event`. After a change that can free capacity or add work it
    /// also logs and applies a tick, so queued jobs do not wait for the timer.
    fn apply(&mut self, event: Event) -> anyhow::Result<Applied> {
        let follow_with_tick = matches!(
            event,
            Event::Submit(_) | Event::Finished { .. } | Event::Cancel(_) | Event::Resolve { .. }
        );
        let at = self.clock.now();
        self.log.append(at, &event)?;
        let mut effects = self.scheduler.apply(at, event);
        let released = effects.iter().any(|effect| matches!(effect, Effect::Released { .. }));
        self.record_stops(&effects);
        if (follow_with_tick || released) && self.tick_needed() {
            let at = self.clock.now();
            self.log.append(at, &Event::Tick)?;
            let tick_effects = self.scheduler.apply(at, Event::Tick);
            self.record_stops(&tick_effects);
            effects.extend(tick_effects);
        }
        Ok(Applied { at, effects })
    }

    fn record_stops(&self, effects: &[Effect]) {
        let mut stops = self.stops.lock().unwrap_or_else(PoisonError::into_inner);
        for effect in effects {
            if let Effect::StopAttempt { attempt, machine } = effect {
                stops.entry(machine.clone()).or_default().insert(*attempt);
            }
        }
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
