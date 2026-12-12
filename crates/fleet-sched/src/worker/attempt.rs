//! One attempt, from its order to the removal of its folder.
//!
//! 1. Prepare the job's folder.
//! 2. Run the class probe once, so later readings can tell what the attempt started.
//! 3. List the attempt in `live`, then ask the service to start it. Run only on `Run`.
//! 4. Start the command in its own process group with the tag, stream its output, heartbeat.
//! 5. Report how it ended. Keep it in `live` until no tagged process is left and the probe finds
//!    nothing the attempt started.
//! 6. Return the artifacts and remove the folder.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use super::{Scan, TAG, Worker, lock};
use crate::api::{AssignOrder, AttemptAnswer, FinishedRequest};
use crate::core::{AttemptId, ExitStatus, ProbeCommand, Refusal, RetryClass, Timestamp};
use crate::http::{Api, is_transient};

/// How long the worker keeps asking to start an attempt while the service is unreachable.
const START_PATIENCE: Duration = Duration::from_secs(60);
/// How long the stop waits after the polite signal before it forces the processes to end.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Runs one attempt and cleans up after it.
pub(super) async fn run(worker: Arc<Worker>, order: AssignOrder) {
    let attempt = order.attempt;
    let (signal, stop) = watch::channel(false);
    lock(&worker.running).insert(attempt, signal);
    let folder = worker.data.join("jobs").join(attempt.to_string());
    run_attempt(&worker, &order, &folder, stop).await;
    lock(&worker.running).remove(&attempt);
    worker.release(attempt);
    if let Err(error) = tokio::fs::remove_dir_all(&folder).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%attempt, %error, "could not remove the job folder");
    }
    if let Err(error) = tokio::fs::remove_file(marker_path(&worker, attempt)).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%attempt, %error, "could not remove the marker file");
    }
}

async fn run_attempt(worker: &Arc<Worker>, order: &AssignOrder, folder: &Path, mut stop: watch::Receiver<bool>) {
    let attempt = order.attempt;
    let log = LogSink::start(worker.api.clone(), attempt);
    if let Err(exit) = prepare(worker, order, folder, &log).await {
        log.flush().await;
        report(worker, attempt, exit).await;
        return;
    }
    if *stop.borrow() {
        return;
    }
    let baseline = match &order.probe {
        Some(probe_command) => probe(probe_command, attempt, &worker.data)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%attempt, %error, "the class probe failed before the start");
                BTreeSet::new()
            }),
        None => BTreeSet::new(),
    };

    worker.hold(attempt).await;
    let Some(deadline) = start(worker, attempt).await else {
        return;
    };

    let exit = match spawn(worker, order, folder) {
        Ok((mut child, marker)) => {
            let pumps = [
                child.stdout.take().map(|out| tokio::spawn(pump(out, log.clone()))),
                child.stderr.take().map(|err| tokio::spawn(pump(err, log.clone()))),
            ];
            let exit = supervise(worker, order, &mut child, &mut stop, deadline).await;
            drop(marker);
            // Output that is still in a pipe arrives in moments. A detached child that keeps the
            // pipe open goes on streaming after the result is reported.
            let _ = tokio::time::timeout(Duration::from_millis(500), async {
                for pump in pumps.into_iter().flatten() {
                    let _ = pump.await;
                }
            })
            .await;
            exit
        }
        Err(error) => {
            log.write(format!("Fleet could not start {}: {error}.\n", order.spec.command[0]).into_bytes())
                .await;
            ExitStatus::Code(127)
        }
    };
    log.flush().await;
    let accepted = report(worker, attempt, exit).await;
    drain(worker, order, &baseline).await;
    if accepted {
        tracing::info!(%attempt, ?exit, "attempt finished and its result was accepted");
    }
}

/// Prepares the job's folder.
async fn prepare(_worker: &Worker, order: &AssignOrder, folder: &Path, log: &LogSink) -> Result<(), ExitStatus> {
    if order.spec.source.is_some() {
        log.write(b"This worker cannot check out source yet.\n".to_vec()).await;
        return Err(ExitStatus::SourceUnavailable);
    }
    if let Err(error) = tokio::fs::create_dir_all(folder).await {
        log.write(format!("Fleet could not create {}: {error}.\n", folder.display()).into_bytes())
            .await;
        return Err(ExitStatus::NotStarted);
    }
    Ok(())
}

/// Asks the service to start the attempt. Returns the local lease deadline when the answer is
/// `Run`. The deadline counts from when the request was sent, so it is never later than the
/// service's own deadline.
async fn start(worker: &Worker, attempt: AttemptId) -> Option<Instant> {
    let first = Instant::now();
    loop {
        let sent = Instant::now();
        match worker
            .api
            .post::<_, AttemptAnswer>(&format!("/attempts/{attempt}/started"), &())
            .await
        {
            Ok(AttemptAnswer::Run { lease_until, now }) => return Some(lease_deadline(sent, lease_until, now)),
            Ok(answer) => {
                tracing::info!(%attempt, ?answer, "the service did not start the attempt");
                return None;
            }
            Err(error) if is_transient(&error) && first.elapsed() < START_PATIENCE => {
                tracing::warn!(%attempt, %error, "could not ask to start the attempt");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(error) => {
                tracing::warn!(%attempt, %error, "gave up asking to start the attempt");
                return None;
            }
        }
    }
}

fn lease_deadline(sent: Instant, lease_until: Timestamp, now: Timestamp) -> Instant {
    sent + Duration::from_millis(lease_until.since(now).0)
}

fn marker_path(worker: &Worker, attempt: AttemptId) -> std::path::PathBuf {
    worker.data.join("tags").join(attempt.to_string())
}

/// Starts the command in the job folder, in its own process group, with the tag in its
/// environment and the attempt's marker file open. Returns the worker's own handle on the
/// marker, which it closes when the command exits.
fn spawn(
    worker: &Worker,
    order: &AssignOrder,
    folder: &Path,
) -> std::io::Result<(tokio::process::Child, std::fs::File)> {
    use std::os::fd::{AsRawFd, BorrowedFd};

    let (program, arguments) = order
        .spec
        .command
        .split_first()
        .ok_or_else(|| std::io::Error::other("the job has no command"))?;
    let marker = std::fs::File::create(marker_path(worker, order.attempt))?;
    let marker_fd = marker.as_raw_fd();
    let mut command = tokio::process::Command::new(program);
    command
        .args(arguments)
        .current_dir(folder)
        .env(TAG, order.attempt.to_string())
        .env("FLEET_JOB", order.attempt.job.to_string())
        .env("FLEET_MACHINE", worker.machine.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // SAFETY: the closure runs in the child between fork and exec. It makes one fcntl system
    // call, which is safe there, on a descriptor that stays open in the parent until the child
    // has started.
    unsafe {
        command.pre_exec(move || {
            // The marker is opened close-on-exec. Clearing that in the child alone keeps it out
            // of every other attempt's commands.
            let fd = BorrowedFd::borrow_raw(marker_fd);
            rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::empty())?;
            Ok(())
        });
    }
    Ok((command.spawn()?, marker))
}

/// Waits for the command to exit while renewing the lease. Stops the attempt's tagged
/// processes when the service refuses the attempt, when a stop order arrives, or when an
/// `Idempotent` attempt's local lease runs out. An `AtMostOnce` attempt runs on after its lease
/// lapses and reports its result.
async fn supervise(
    worker: &Arc<Worker>,
    order: &AssignOrder,
    child: &mut tokio::process::Child,
    stop: &mut watch::Receiver<bool>,
    mut deadline: Instant,
) -> ExitStatus {
    let attempt = order.attempt;
    let every = Duration::from_millis(worker.settings.heartbeat_every.0);
    let mut beat = tokio::time::interval_at(Instant::now() + every, every);
    let mut renewing = true;
    let mut stopping = false;
    let mut listening = true;
    let stop_now = |reason: &str| {
        tracing::info!(%attempt, reason, "stopping the attempt");
        tokio::spawn(stop_tagged(Arc::clone(worker), attempt));
    };
    loop {
        tokio::select! {
            status = child.wait() => {
                return match status {
                    Ok(status) => exit_status(status),
                    Err(error) => {
                        tracing::warn!(%attempt, %error, "could not wait for the command");
                        ExitStatus::Code(-1)
                    }
                };
            }
            _ = beat.tick(), if renewing => {
                let sent = Instant::now();
                let request = worker
                    .api
                    .request(Method::POST, &format!("/attempts/{attempt}/heartbeat"), Duration::ZERO)
                    .timeout(every)
                    .json(&());
                match worker.api.json::<AttemptAnswer>(request).await {
                    Ok(AttemptAnswer::Renewed { lease_until, now }) => deadline = lease_deadline(sent, lease_until, now),
                    Ok(AttemptAnswer::Refused { refusal: Refusal::LeaseLapsed }) => renewing = false,
                    Ok(answer) => {
                        renewing = false;
                        if !stopping {
                            stopping = true;
                            stop_now(&format!("the service answered the heartbeat with {answer:?}"));
                        }
                    }
                    Err(error) => tracing::warn!(%attempt, %error, "could not renew the lease"),
                }
            }
            () = tokio::time::sleep_until(deadline), if !stopping && order.spec.retry == RetryClass::Idempotent => {
                stopping = true;
                renewing = false;
                stop_now("the lease ran out before the worker could renew it");
            }
            changed = stop.changed(), if listening && !stopping => {
                if changed.is_err() {
                    listening = false;
                } else if *stop.borrow() {
                    stopping = true;
                    renewing = false;
                    stop_now("the service sent a stop order");
                }
            }
        }
    }
}

fn exit_status(status: std::process::ExitStatus) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => ExitStatus::Code(code),
        (None, Some(signal)) => ExitStatus::Signal(signal),
        (None, None) => ExitStatus::Code(-1),
    }
}

/// Reports how the attempt ended, retrying while the service is unreachable. Returns whether
/// the service accepted the result.
async fn report(worker: &Worker, attempt: AttemptId, exit: ExitStatus) -> bool {
    let mut delay = Duration::from_millis(500);
    loop {
        match worker
            .api
            .post::<_, AttemptAnswer>(&format!("/attempts/{attempt}/finished"), &FinishedRequest { exit })
            .await
        {
            Ok(AttemptAnswer::Accepted { .. }) => return true,
            Ok(answer) => {
                tracing::info!(%attempt, ?answer, "the service did not accept the result");
                return false;
            }
            Err(error) if is_transient(&error) => {
                tracing::warn!(%attempt, %error, "could not report the result");
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(5));
            }
            Err(error) => {
                tracing::warn!(%attempt, %error, "the service refused the result report");
                return false;
            }
        }
    }
}

/// Waits until no process carries the attempt's tag and the class probe finds nothing that the
/// attempt started.
async fn drain(worker: &Worker, order: &AssignOrder, baseline: &BTreeSet<String>) {
    let attempt = order.attempt;
    let every = Duration::from_millis(worker.settings.observe_every.0);
    loop {
        let tagged = worker.scan(Scan::SinceLive).await.remove(&attempt).is_some();
        let held = match &order.probe {
            Some(probe_command) if !tagged => match probe(probe_command, attempt, &worker.data).await {
                Ok(found) => found.difference(baseline).next().is_some(),
                Err(error) => {
                    tracing::warn!(%attempt, %error, "the class probe failed, so the reservation stays");
                    true
                }
            },
            Some(_) | None => false,
        };
        if !tagged && !held {
            return;
        }
        tokio::time::sleep(every).await;
    }
}

/// Runs a class probe in `folder`, outside every job folder so it is never taken for part of an
/// attempt. Each line it prints names one resource that is held now.
async fn probe(probe: &ProbeCommand, attempt: AttemptId, folder: &Path) -> anyhow::Result<BTreeSet<String>> {
    let (program, arguments) = probe
        .0
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("The class probe is empty."))?;
    let mut command = tokio::process::Command::new(program);
    command
        .args(arguments)
        .env("FLEET_PROBE_ATTEMPT", attempt.to_string())
        .env_remove(TAG)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .current_dir(folder);
    let output = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .map_err(|_| anyhow::anyhow!("The class probe ran longer than 30 seconds."))??;
    if !output.status.success() {
        anyhow::bail!("The class probe exited with {}.", output.status);
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Stops every process that carries the attempt's tag: a polite signal first, then a forced
/// end after [`STOP_GRACE`]. It touches no process without the tag.
pub(super) async fn stop_tagged(worker: Arc<Worker>, attempt: AttemptId) {
    let started = Instant::now();
    loop {
        let Some(tagged) = worker.scan(Scan::Full).await.remove(&attempt) else {
            return;
        };
        let signal = if started.elapsed() < STOP_GRACE {
            rustix::process::Signal::TERM
        } else {
            rustix::process::Signal::KILL
        };
        for pid in tagged.pids {
            let raw = i32::try_from(pid.as_u32()).ok();
            if let Some(pid) = raw.and_then(rustix::process::Pid::from_raw) {
                // The process may have ended since the scan. That is the goal, so the error is fine.
                let _ = rustix::process::kill_process(pid, signal);
            }
        }
        if started.elapsed() > STOP_GRACE * 3 {
            tracing::warn!(%attempt, "tagged processes are still running after the forced stop");
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Reads a pipe and sends what it reads to the log.
async fn pump(mut pipe: impl AsyncRead + Unpin, log: LogSink) {
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        match pipe.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => log.write(buffer[..read].to_vec()).await,
        }
    }
}

enum LogMessage {
    Data(Vec<u8>),
    Flush(oneshot::Sender<()>),
}

/// Sends an attempt's output to the service in order, in batches.
#[derive(Clone)]
struct LogSink {
    sender: mpsc::Sender<LogMessage>,
}

impl LogSink {
    fn start(api: Api, attempt: AttemptId) -> LogSink {
        let (sender, mut receiver) = mpsc::channel::<LogMessage>(64);
        tokio::spawn(async move {
            let path = format!("/attempts/{attempt}/log");
            while let Some(message) = receiver.recv().await {
                let mut batch = Vec::new();
                let mut flushes = Vec::new();
                let mut next = Some(message);
                while let Some(message) = next.take() {
                    match message {
                        LogMessage::Data(bytes) => batch.extend(bytes),
                        LogMessage::Flush(done) => flushes.push(done),
                    }
                    if batch.len() < 256 * 1024 {
                        next = receiver.try_recv().ok();
                    }
                }
                if !batch.is_empty() {
                    send_log(&api, &path, batch).await;
                }
                for done in flushes {
                    let _ = done.send(());
                }
            }
        });
        LogSink { sender }
    }

    async fn write(&self, bytes: Vec<u8>) {
        // The sender task lives as long as any sink, so a send fails only at shutdown.
        let _ = self.sender.send(LogMessage::Data(bytes)).await;
    }

    /// Waits until everything written so far has been sent.
    async fn flush(&self) {
        let (done, wait) = oneshot::channel();
        if self.sender.send(LogMessage::Flush(done)).await.is_ok() {
            let _ = wait.await;
        }
    }
}

async fn send_log(api: &Api, path: &str, batch: Vec<u8>) {
    for _ in 0..3 {
        let request = api.request(Method::POST, path, Duration::ZERO).body(batch.clone());
        match api.send(request).await {
            Ok(_) => return,
            Err(error) if is_transient(&error) => {
                tracing::warn!(%error, "could not send output, trying again");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(error) => {
                tracing::warn!(%error, "the service refused output");
                return;
            }
        }
    }
}
