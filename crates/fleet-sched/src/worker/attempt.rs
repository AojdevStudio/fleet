//! One attempt, from its order to the removal of its folder.
//!
//! 1. Prepare the job's folder: fetch the bundle, check the snapshot out, and check the files on
//!    disk against the snapshot's tree.
//! 2. Run the class probe once, so later readings can tell what the attempt started.
//! 3. List the attempt in `live`, then ask the service to start it. Run only on `Run`.
//! 4. Start the command in its own process group with the tag, stream its output, heartbeat.
//! 5. Report how it ended. Keep it in `live` until no tagged process is left and the probe finds
//!    nothing the attempt started.
//! 6. Return the named artifacts with a SHA-256 each, and remove the worktree.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use super::{Scan, TAG, Worker, lock};
use crate::api::{ArtifactFile, ArtifactManifest, AssignOrder, AttemptAnswer, FinishedRequest};
use crate::core::{AttemptId, CleanupOutcome, ExitStatus, ProbeCommand, Refusal, RetryClass, SourceRef, Timestamp};
use crate::http::{Api, is_transient};
use crate::source::CheckoutError;

/// How long the worker keeps asking to start an attempt while the service is unreachable.
const START_PATIENCE: Duration = Duration::from_secs(60);
/// How long the worker waits before it reports that an attempt never started because the
/// service could not be reached. It keeps a lost connection from becoming a fast retry loop.
const NOT_STARTED_PAUSE: Duration = Duration::from_secs(5);
/// How long the stop waits after the polite signal before it forces the processes to end.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// Variables that carry the worker's token or its own configuration. No job or probe gets them.
const WORKER_ONLY: [&str; 6] = [
    "FLEET_TOKEN",
    "FLEET_TOKEN_FILE",
    "FLEET_SERVER",
    "FLEET_MACHINE",
    "FLEET_WORKER_DATA",
    "FLEET_LOG",
];

/// Runs one attempt and cleans up after it.
pub(super) async fn run(worker: Arc<Worker>, order: AssignOrder) {
    let attempt = order.attempt;
    let (signal, stop) = watch::channel(false);
    lock(&worker.running).insert(attempt, signal);
    let folder = worker.data.join("jobs").join(attempt.to_string());
    run_attempt(&worker, &order, &folder, stop).await;
    lock(&worker.running).remove(&attempt);
    worker.release(attempt);
}

/// Stops an orphan attempt (from a stop order for an attempt this worker process did not spawn),
/// removes its job folder and marker, and reports failed cleanup if anything could not be cleaned.
pub(super) async fn stop_orphan(worker: Arc<Worker>, attempt: AttemptId) {
    let stop_result = stop_tagged(Arc::clone(&worker), attempt).await;
    let folder = worker.data.join("jobs").join(attempt.to_string());
    let file_result = cleanup_files(&worker, None, &folder, attempt).await;
    let cleanup = combine_cleanup(stop_result, file_result);
    if matches!(cleanup, CleanupOutcome::Failed { .. }) {
        report(&worker, attempt, ExitStatus::LeaseLost, cleanup).await;
    }
}

async fn run_attempt(worker: &Arc<Worker>, order: &AssignOrder, folder: &Path, mut stop: watch::Receiver<bool>) {
    let attempt = order.attempt;
    let log = LogSink::start(worker.api.clone(), attempt);
    if let Err(exit) = prepare(worker, order, folder, &log).await {
        log.flush().await;
        let files = cleanup_files(worker, order.spec.source.as_ref(), folder, attempt).await;
        report(worker, attempt, exit, combine_cleanup(Ok(()), files)).await;
        return;
    }
    if *stop.borrow() {
        let files = cleanup_files(worker, order.spec.source.as_ref(), folder, attempt).await;
        if let Err(reason) = files {
            report(
                worker,
                attempt,
                ExitStatus::NotStarted,
                CleanupOutcome::Failed { reason },
            )
            .await;
        }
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
    let deadline = match start(worker, attempt).await {
        Start::Run(deadline) if deadline > Instant::now() => deadline,
        Start::Refused => {
            let files = cleanup_files(worker, order.spec.source.as_ref(), folder, attempt).await;
            if let Err(reason) = files {
                report(
                    worker,
                    attempt,
                    ExitStatus::NotStarted,
                    CleanupOutcome::Failed { reason },
                )
                .await;
            }
            return;
        }
        // The service may already treat the attempt as started, so it must hear that the
        // command never ran. An `AtMostOnce` job that needs confirmation is then queued again.
        Start::Run(_) => {
            log.write(
                b"The answer to the start request arrived after the lease ran out, so the worker did not start the command.\n"
                    .to_vec(),
            )
            .await;
            log.flush().await;
            let files = cleanup_files(worker, order.spec.source.as_ref(), folder, attempt).await;
            report(worker, attempt, ExitStatus::NotStarted, combine_cleanup(Ok(()), files)).await;
            return;
        }
        Start::Unreachable => {
            let files = cleanup_files(worker, order.spec.source.as_ref(), folder, attempt).await;
            report(worker, attempt, ExitStatus::NotStarted, combine_cleanup(Ok(()), files)).await;
            return;
        }
    };
    // A stop order that arrived while the start request was on its way back wins.
    if *stop.borrow() {
        let files = cleanup_files(worker, order.spec.source.as_ref(), folder, attempt).await;
        if let Err(reason) = files {
            report(
                worker,
                attempt,
                ExitStatus::NotStarted,
                CleanupOutcome::Failed { reason },
            )
            .await;
        }
        return;
    }

    let mut supervised = match spawn(worker, order, folder) {
        Ok((mut child, marker)) => {
            let pumps = [
                child.stdout.take().map(|out| tokio::spawn(pump(out, log.clone()))),
                child.stderr.take().map(|err| tokio::spawn(pump(err, log.clone()))),
            ];
            let outcome = supervise(worker, order, &mut child, &mut stop, deadline).await;
            drop(marker);
            // Output that is still in a pipe arrives in moments. A detached child that keeps the
            // pipe open goes on streaming after the command exits.
            let _ = tokio::time::timeout(Duration::from_millis(500), async {
                for pump in pumps.into_iter().flatten() {
                    let _ = pump.await;
                }
            })
            .await;
            outcome
        }
        Err(error) => {
            log.write(format!("Fleet could not start {}: {error}.\n", order.spec.command[0]).into_bytes())
                .await;
            SuperviseOutcome {
                exit: ExitStatus::Code(127),
                stop_task: None,
                deadline,
                renewing: true,
                stopped: false,
            }
        }
    };
    log.flush().await;

    let stop_result = if let Some(handle) = supervised.stop_task.take() {
        match handle.await {
            Ok(result) => result,
            Err(error) => Err(format!("The stop task failed: {error}.")),
        }
    } else if !supervised.stopped {
        drain(
            worker,
            order,
            &baseline,
            &mut stop,
            &mut supervised.deadline,
            supervised.renewing,
            &mut supervised.exit,
            &mut supervised.stopped,
        )
        .await
    } else {
        Ok(())
    };

    if stop_result.is_ok()
        && !supervised.stopped
        && !order.spec.artifacts.is_empty()
        && matches!(supervised.exit, ExitStatus::Code(_) | ExitStatus::Signal(_))
    {
        return_artifacts(worker, order, folder).await;
    }

    let file_result = cleanup_files(worker, order.spec.source.as_ref(), folder, attempt).await;
    let cleanup = combine_cleanup(stop_result, file_result);
    let accepted = report(worker, attempt, supervised.exit, cleanup).await;
    if accepted {
        tracing::info!(%attempt, exit = ?supervised.exit, "attempt finished and its result was accepted");
    }
}

/// Removes the attempt's worktree (when sourced), job folder, and marker file. Any failure is
/// returned as a sentence so the finish report opens a quarantine on this machine.
async fn cleanup_files(
    worker: &Worker,
    source: Option<&SourceRef>,
    folder: &Path,
    attempt: AttemptId,
) -> Result<(), String> {
    let mut errors = Vec::new();
    if let Some(source) = source.cloned() {
        let _cache = worker.cache.lock().await;
        let caches = worker.data.join("cache");
        let worktree = folder.to_owned();
        let removed =
            tokio::task::spawn_blocking(move || crate::source::remove_worktree(&caches, &source, &worktree, attempt))
                .await;
        match removed {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(%attempt, error = %format!("{error:#}"), "could not remove the worktree");
                errors.push(format!("Could not remove the worktree: {error:#}."));
            }
            Err(error) => {
                tracing::warn!(%attempt, %error, "worktree removal task failed");
                errors.push(format!("Could not remove the worktree: {error}."));
            }
        }
    }
    if let Err(error) = tokio::fs::remove_dir_all(folder).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%attempt, %error, "could not remove the job folder");
        errors.push(format!("Could not remove the job folder: {error}."));
    }
    if let Err(error) = tokio::fs::remove_file(marker_path(worker, attempt)).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%attempt, %error, "could not remove the marker file");
        errors.push(format!("Could not remove the marker file: {error}."));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join(" "))
    }
}

fn combine_cleanup(stop: Result<(), String>, files: Result<(), String>) -> CleanupOutcome {
    match (stop, files) {
        (Ok(()), Ok(())) => CleanupOutcome::Clean,
        (Err(reason), Ok(())) | (Ok(()), Err(reason)) => CleanupOutcome::Failed { reason },
        (Err(stop_reason), Err(file_reason)) => CleanupOutcome::Failed {
            reason: format!("{stop_reason} {file_reason}"),
        },
    }
}

/// Prepares the job's folder: an empty folder, or a checkout of the job's source that matches
/// the snapshot. Returns the exit status to report when the command cannot run.
///
/// A failure on this machine fails the job as `SourceUnavailable`, with the cause in the job's
/// log. Reporting it as `NotStarted` would queue the job again, and placement would most likely
/// pick this machine again, without end. Only a broken connection to the service is reported as
/// `NotStarted`, after a pause.
async fn prepare(worker: &Worker, order: &AssignOrder, folder: &Path, log: &LogSink) -> Result<(), ExitStatus> {
    let attempt = order.attempt;
    let Some(source) = order.spec.source.clone() else {
        if let Err(error) = tokio::fs::create_dir_all(folder).await {
            log.write(format!("Fleet could not create {}: {error}.\n", folder.display()).into_bytes())
                .await;
            return Err(ExitStatus::SourceUnavailable);
        }
        return Ok(());
    };
    if tokio::fs::try_exists(folder).await.unwrap_or(false) {
        // A worker that crashed while it checked this attempt out left the folder, and perhaps
        // its worktree entry, behind. Nothing of the attempt runs yet: it has not started.
        if let Err(error) = tokio::fs::remove_dir_all(folder).await {
            tracing::warn!(%attempt, %error, "could not remove a leftover job folder");
        }
        let _cache = worker.cache.lock().await;
        let (caches, leftover, source) = (worker.data.join("cache"), folder.to_owned(), source.clone());
        let pruned =
            tokio::task::spawn_blocking(move || crate::source::remove_worktree(&caches, &source, &leftover, attempt))
                .await;
        if let Ok(Err(error)) = pruned {
            tracing::info!(%attempt, error = %format!("{error:#}"), "no leftover worktree to prune");
        }
    }
    let bundles = worker.data.join("bundles");
    let bundle = bundles.join(format!("{attempt}.bundle"));
    let downloaded = match tokio::fs::create_dir_all(&bundles).await {
        Ok(()) => worker
            .api
            .download(&format!("/bundles/{}", source.commit), &bundle)
            .await
            .map(drop),
        Err(error) => Err(crate::http::CallError::Service {
            status: 0,
            message: format!("Fleet could not create {}: {error}.", bundles.display()),
        }),
    };
    if let Err(error) = downloaded {
        let _ = tokio::fs::remove_file(&bundle).await;
        log.write(format!("The worker could not get the bundle: {error}\n").into_bytes())
            .await;
        return Err(if crate::http::is_transient(&error) {
            tokio::time::sleep(NOT_STARTED_PAUSE).await;
            ExitStatus::NotStarted
        } else {
            ExitStatus::SourceUnavailable
        });
    }
    let result = {
        let _cache = worker.cache.lock().await;
        let caches = worker.data.join("cache");
        let target = folder.to_owned();
        let bundle = bundle.clone();
        tokio::task::spawn_blocking(move || crate::source::checkout(&caches, &source, &bundle, &target, attempt)).await
    };
    // The bundle is applied or useless now, so the copy goes either way.
    let _ = tokio::fs::remove_file(&bundle).await;
    let error = match result {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(error)) => error,
        Err(error) => CheckoutError::Failed(error.to_string()),
    };
    log.write(format!("{error}\n").into_bytes()).await;
    Err(match error {
        CheckoutError::Unavailable(_) | CheckoutError::Failed(_) => ExitStatus::SourceUnavailable,
        CheckoutError::Mismatch(_) => ExitStatus::SourceMismatch,
    })
}

/// Hashes and uploads the named artifact paths, then the manifest. It runs only after nothing of
/// the attempt is left, so no late child can change a file after its hash is taken.
async fn return_artifacts(worker: &Worker, order: &AssignOrder, folder: &Path) {
    let attempt = order.attempt;
    let named = order.spec.artifacts.clone();
    let root = folder.to_owned();
    let Ok((files, missing)) = tokio::task::spawn_blocking(move || collect_artifacts(&root, &named)).await else {
        return;
    };
    let mut manifest = ArtifactManifest {
        files: Vec::new(),
        missing,
    };
    for (index, (artifact, path)) in files.into_iter().enumerate() {
        let target = format!("/attempts/{attempt}/artifacts/{index}?sha256={}", artifact.sha256);
        let mut sent = false;
        for _ in 0..3 {
            match worker.api.put_file(&target, &path).await {
                Ok(()) => {
                    sent = true;
                    break;
                }
                Err(error) => {
                    tracing::warn!(%attempt, %error, "could not upload an artifact");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        if !sent {
            manifest
                .missing
                .push(format!("The worker could not upload {}.", artifact.path));
            break;
        }
        manifest.files.push(artifact);
    }
    if let Err(error) = worker
        .api
        .post_quiet(&format!("/attempts/{attempt}/artifacts"), &manifest)
        .await
    {
        tracing::warn!(%attempt, %error, "could not send the artifact list");
    }
}

/// Lists the files under each named path with their size and SHA-256.
fn collect_artifacts(root: &Path, named: &[String]) -> (Vec<(ArtifactFile, PathBuf)>, Vec<String>) {
    let mut files = Vec::new();
    let mut missing = Vec::new();
    let mut pending: Vec<String> = named.to_vec();
    pending.reverse();
    while let Some(relative) = pending.pop() {
        if !crate::api::is_relative_path(&relative) {
            missing.push(format!("{relative} is not inside the job's folder."));
            continue;
        }
        let path = root.join(&relative);
        let Ok(metadata) = path.symlink_metadata() else {
            missing.push(format!("{relative} does not exist."));
            continue;
        };
        if metadata.is_dir() {
            let Ok(entries) = std::fs::read_dir(&path) else {
                missing.push(format!("Fleet could not read the folder {relative}."));
                continue;
            };
            let mut names: Vec<String> = entries
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .map(|name| format!("{}/{name}", relative.trim_end_matches('/')))
                .collect();
            names.sort_unstable_by(|a, b| b.cmp(a));
            pending.extend(names);
        } else if metadata.is_file() {
            match sha256_file(&path) {
                Ok(sha256) => files.push((
                    ArtifactFile {
                        path: relative,
                        size: metadata.len(),
                        sha256,
                        executable: metadata.permissions().mode() & 0o111 != 0,
                    },
                    path,
                )),
                Err(error) => missing.push(format!("Fleet could not read {relative}: {error}.")),
            }
        } else {
            missing.push(format!("{relative} is not a regular file."));
        }
    }
    (files, missing)
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hex::encode(hasher.finalize()));
        }
        hasher.update(&buffer[..read]);
    }
}

/// What came of asking the service to start an attempt.
enum Start {
    /// Run the command until this local deadline. It may already have passed.
    Run(Instant),
    /// The service refused. It already knows the attempt does not run.
    Refused,
    /// The worker gave up asking. The service may have accepted a start it never heard back.
    Unreachable,
}

/// Asks the service to start the attempt. The local lease deadline counts from when the request
/// was sent, so it is never later than the service's own deadline.
async fn start(worker: &Worker, attempt: AttemptId) -> Start {
    let first = Instant::now();
    loop {
        let sent = Instant::now();
        match worker
            .api
            .post::<_, AttemptAnswer>(&format!("/attempts/{attempt}/started"), &())
            .await
        {
            Ok(AttemptAnswer::Run { lease_until, now }) => return Start::Run(lease_deadline(sent, lease_until, now)),
            Ok(answer) => {
                tracing::info!(%attempt, ?answer, "the service did not start the attempt");
                return Start::Refused;
            }
            Err(error) if is_transient(&error) && first.elapsed() < START_PATIENCE => {
                tracing::warn!(%attempt, %error, "could not ask to start the attempt");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(error) => {
                tracing::warn!(%attempt, %error, "gave up asking to start the attempt");
                return Start::Unreachable;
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
    for name in WORKER_ONLY {
        command.env_remove(name);
    }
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

struct SuperviseOutcome {
    exit: ExitStatus,
    stop_task: Option<tokio::task::JoinHandle<Result<(), String>>>,
    deadline: Instant,
    renewing: bool,
    stopped: bool,
}

/// Waits for the command to exit while renewing the lease. Stops the attempt's tagged
/// processes when the service refuses the attempt, when a stop order arrives, or when an
/// `Idempotent` attempt's local lease runs out. An `AtMostOnce` attempt runs on after its lease
/// lapses and reports its result. An attempt stopped for its lease reports `LeaseLost`, because
/// how the command ended then is not the job's result.
async fn supervise(
    worker: &Arc<Worker>,
    order: &AssignOrder,
    child: &mut tokio::process::Child,
    stop: &mut watch::Receiver<bool>,
    mut deadline: Instant,
) -> SuperviseOutcome {
    let attempt = order.attempt;
    let every = Duration::from_millis(worker.settings.heartbeat_every.0);
    let mut beat = tokio::time::interval_at(Instant::now() + every, every);
    let mut renewing = true;
    let mut stopping = false;
    let mut lease_lost = false;
    let mut listening = true;
    let mut stop_task: Option<tokio::task::JoinHandle<Result<(), String>>> = None;
    let mut stop_now = |reason: &str| {
        tracing::info!(%attempt, reason, "stopping the attempt");
        stop_task = Some(tokio::spawn(stop_tagged(Arc::clone(worker), attempt)));
    };
    loop {
        tokio::select! {
            status = child.wait() => {
                let exit = match status {
                    _ if lease_lost => ExitStatus::LeaseLost,
                    Ok(status) => exit_status(status),
                    Err(error) => {
                        tracing::warn!(%attempt, %error, "could not wait for the command");
                        ExitStatus::Code(-1)
                    }
                };
                return SuperviseOutcome {
                    exit,
                    stop_task,
                    deadline,
                    renewing,
                    stopped: stopping,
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
                lease_lost = true;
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

/// Reports how the attempt ended and whether cleanup succeeded, retrying while the service is
/// unreachable. Returns whether the service accepted the result.
async fn report(worker: &Worker, attempt: AttemptId, exit: ExitStatus, cleanup: CleanupOutcome) -> bool {
    let mut delay = Duration::from_millis(500);
    let body = FinishedRequest {
        exit,
        cleanup: Some(cleanup),
    };
    loop {
        match worker
            .api
            .post::<_, AttemptAnswer>(&format!("/attempts/{attempt}/finished"), &body)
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
/// attempt started, continuing to renew the lease while detached children drain.
#[expect(
    clippy::too_many_arguments,
    reason = "shares the supervision lease and stop state with supervise"
)]
async fn drain(
    worker: &Arc<Worker>,
    order: &AssignOrder,
    baseline: &BTreeSet<String>,
    stop: &mut watch::Receiver<bool>,
    deadline: &mut Instant,
    mut renewing: bool,
    exit: &mut ExitStatus,
    stopped: &mut bool,
) -> Result<(), String> {
    let attempt = order.attempt;
    let poll_every = Duration::from_millis(worker.settings.observe_every.0);
    let beat_every = Duration::from_millis(worker.settings.heartbeat_every.0);
    let mut beat = tokio::time::interval_at(Instant::now() + beat_every, beat_every);
    let mut listening = true;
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
            return Ok(());
        }
        let sleep = tokio::time::sleep(poll_every);
        tokio::pin!(sleep);
        tokio::select! {
            () = &mut sleep => {}
            _ = beat.tick(), if renewing => {
                let sent = Instant::now();
                let request = worker
                    .api
                    .request(Method::POST, &format!("/attempts/{attempt}/heartbeat"), Duration::ZERO)
                    .timeout(beat_every)
                    .json(&());
                match worker.api.json::<AttemptAnswer>(request).await {
                    Ok(AttemptAnswer::Renewed { lease_until, now }) => *deadline = lease_deadline(sent, lease_until, now),
                    Ok(AttemptAnswer::Refused { refusal: Refusal::LeaseLapsed }) => renewing = false,
                    Ok(answer) => {
                        *stopped = true;
                        tracing::info!(%attempt, ?answer, "stopping draining attempt after heartbeat answer");
                        return stop_tagged(Arc::clone(worker), attempt).await;
                    }
                    Err(error) => tracing::warn!(%attempt, %error, "could not renew the lease while draining"),
                }
            }
            () = tokio::time::sleep_until(*deadline), if order.spec.retry == RetryClass::Idempotent => {
                *stopped = true;
                *exit = ExitStatus::LeaseLost;
                tracing::info!(%attempt, "stopping draining attempt because its lease ran out");
                return stop_tagged(Arc::clone(worker), attempt).await;
            }
            changed = stop.changed(), if listening => {
                if changed.is_err() {
                    listening = false;
                } else if *stop.borrow() {
                    *stopped = true;
                    tracing::info!(%attempt, "stopping draining attempt on service stop order");
                    return stop_tagged(Arc::clone(worker), attempt).await;
                }
            }
        }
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
    for name in WORKER_ONLY {
        command.env_remove(name);
    }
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

/// Stops every process that carries the attempt's tag or holds its marker file: a polite signal
/// first, then a forced end after [`STOP_GRACE`]. It touches no other process, not even one whose
/// working folder is inside the job's folder, because Fleet did not start that one.
///
/// Returns `Err` when tagged processes are still running after the forced stop gives up.
pub(super) async fn stop_tagged(worker: Arc<Worker>, attempt: AttemptId) -> Result<(), String> {
    stop_tagged_loop(
        attempt,
        STOP_GRACE,
        Duration::from_millis(500),
        || {
            let worker = Arc::clone(&worker);
            async move {
                worker
                    .scan(Scan::Full)
                    .await
                    .remove(&attempt)
                    .map(|tagged| tagged.marked)
                    .unwrap_or_default()
            }
        },
        |pid, signal| {
            let raw = i32::try_from(pid.as_u32()).ok();
            if let Some(pid) = raw.and_then(rustix::process::Pid::from_raw) {
                // The process may have ended since the scan. That is the goal, so the error is fine.
                let _ = rustix::process::kill_process(pid, signal);
            }
        },
    )
    .await
}

async fn stop_tagged_loop<ScanFn, ScanFut, KillFn>(
    attempt: AttemptId,
    grace: Duration,
    poll: Duration,
    mut scan: ScanFn,
    mut kill: KillFn,
) -> Result<(), String>
where
    ScanFn: FnMut() -> ScanFut,
    ScanFut: std::future::Future<Output = Vec<sysinfo::Pid>>,
    KillFn: FnMut(sysinfo::Pid, rustix::process::Signal),
{
    let started = Instant::now();
    loop {
        let marked = scan().await;
        if marked.is_empty() {
            return Ok(());
        }
        let signal = if started.elapsed() < grace {
            rustix::process::Signal::TERM
        } else {
            rustix::process::Signal::KILL
        };
        for pid in marked {
            kill(pid, signal);
        }
        if started.elapsed() >= grace * 3 {
            tracing::warn!(%attempt, "tagged processes are still running after the forced stop");
            return Err("Tagged processes were still running after the forced stop gave up.".to_owned());
        }
        tokio::time::sleep(poll).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::core::{Fence, JobId};

    #[tokio::test]
    async fn stop_tagged_loop_fails_when_process_survives_forced_stop() {
        let attempt = AttemptId {
            job: JobId(7),
            fence: Fence(1),
        };
        let signals = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&signals);
        let result = stop_tagged_loop(
            attempt,
            Duration::from_millis(20),
            Duration::from_millis(5),
            || async { vec![sysinfo::Pid::from_u32(42_424)] },
            move |_pid, signal| {
                recorded.lock().expect("lock signals").push(signal);
            },
        )
        .await;
        let reason = result.expect_err("a surviving process must count as failed cleanup");
        assert!(reason.contains("forced stop"), "{reason}");
        let sent = signals.lock().expect("lock signals");
        assert!(sent.contains(&rustix::process::Signal::TERM), "{sent:?}");
        assert!(sent.contains(&rustix::process::Signal::KILL), "{sent:?}");
        assert!(matches!(
            combine_cleanup(Err(reason), Ok(())),
            CleanupOutcome::Failed { .. }
        ));
    }

    #[tokio::test]
    async fn stop_tagged_loop_succeeds_when_processes_exit() {
        let attempt = AttemptId {
            job: JobId(8),
            fence: Fence(1),
        };
        let scans = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&scans);
        let result = stop_tagged_loop(
            attempt,
            Duration::from_millis(50),
            Duration::from_millis(5),
            move || {
                let n = count.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        vec![sysinfo::Pid::from_u32(42_425)]
                    } else {
                        Vec::new()
                    }
                }
            },
            |_pid, _signal| {},
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(combine_cleanup(result, Ok(())), CleanupOutcome::Clean);
    }

    #[test]
    fn cleanup_outcome_wire_rule_fails_closed_for_ran_and_allows_never_ran() {
        for exit in [
            ExitStatus::Code(0),
            ExitStatus::Code(1),
            ExitStatus::Signal(9),
            ExitStatus::LeaseLost,
        ] {
            assert!(
                matches!(CleanupOutcome::resolve_wire(exit, None), CleanupOutcome::Failed { .. }),
                "{exit:?} without cleanup must fail closed"
            );
        }
        for exit in [
            ExitStatus::NotStarted,
            ExitStatus::SourceUnavailable,
            ExitStatus::SourceMismatch,
        ] {
            assert_eq!(
                CleanupOutcome::resolve_wire(exit, None),
                CleanupOutcome::Clean,
                "{exit:?} never ran so omitted cleanup stays clean"
            );
            let explicit_fail = CleanupOutcome::Failed {
                reason: "folder locked".to_owned(),
            };
            assert_eq!(
                CleanupOutcome::resolve_wire(exit, Some(explicit_fail.clone())),
                explicit_fail,
                "explicit failed cleanup on {exit:?} must still be honored"
            );
        }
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
