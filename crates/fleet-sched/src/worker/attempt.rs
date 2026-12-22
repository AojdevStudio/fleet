//! One attempt, from its order to the removal of its folder.
//!
//! 1. Prepare the job's folder: fetch the bundle, check the snapshot out, and check the files on
//!    disk against the snapshot's tree.
//! 2. Run the class probe once, so later readings can tell what the attempt started.
//! 3. List the attempt in `live`, then ask the service to start it. Run only on `Run`.
//! 4. Start the command in its own process group with the tag, and stream its output.
//! 5. Wait until no tagged process is left and the probe finds nothing the attempt started.
//! 6. Return the named artifacts with a SHA-256 each, and remove the attempt's files.
//! 7. Report how the command ended and whether anything of the attempt is left.
//!
//! [`Lease`] renews the lease from step 4 until the report of step 7 is answered. The worker stops
//! an attempt when the service wants it gone, or when the lease runs out while the command runs.
//! Then it looks again as in step 5. What it still finds is a failed cleanup.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, Serialize};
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
/// How long a stop waits after the polite signal before it forces the processes to end. What the
/// class probe finds, and the command itself, get as long again to go after the processes.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// How often a stop looks again.
const STOP_POLL: Duration = Duration::from_millis(500);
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
    run_attempt(&worker, &order, stop).await;
    lock(&worker.running).remove(&attempt);
    worker.release(attempt);
}

/// Stops an attempt that an earlier run of the worker started, and removes its files. Reports only
/// a failed cleanup: the job has moved on, and the next observation shows that the attempt is gone.
pub(super) async fn stop_orphan(worker: Arc<Worker>, attempt: AttemptId) {
    let (started, stopped) = match Started::load(&worker, attempt).await {
        Ok(started) => {
            let stopped = stop(&worker, attempt, &started).await;
            (started, stopped)
        }
        Err(reason) => (Started::default(), stop_tagged(&worker, attempt).await.and(Err(reason))),
    };
    let cleanup = clean_up(&worker, attempt, started.source.as_ref(), stopped).await;
    if cleanup != CleanupOutcome::Clean {
        report(&worker, attempt, ExitStatus::LeaseLost, cleanup).await;
    }
}

/// What a stop has to know about an attempt. It is on disk from before the start until the
/// cleanup, so a later run of the worker can still stop the attempt and see what is left of it.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Started {
    source: Option<SourceRef>,
    probe: Option<ProbeCommand>,
    /// What the class probe found before the start.
    baseline: BTreeSet<String>,
}

impl Started {
    async fn save(&self, worker: &Worker, attempt: AttemptId) -> anyhow::Result<()> {
        Ok(tokio::fs::write(started_path(worker, attempt), serde_json::to_vec(self)?).await?)
    }

    /// Reads what an earlier run of the worker saved. No file means that it cleaned up already.
    async fn load(worker: &Worker, attempt: AttemptId) -> Result<Started, String> {
        let unreadable = |error: &dyn std::fmt::Display| {
            format!("The worker cannot tell what the attempt left, because it could not read its record: {error}.")
        };
        match tokio::fs::read(started_path(worker, attempt)).await {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| unreadable(&error)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Started::default()),
            Err(error) => Err(unreadable(&error)),
        }
    }
}

fn folder(worker: &Worker, attempt: AttemptId) -> PathBuf {
    worker.data.join("jobs").join(attempt.to_string())
}

fn marker_path(worker: &Worker, attempt: AttemptId) -> PathBuf {
    worker.data.join("tags").join(attempt.to_string())
}

fn started_path(worker: &Worker, attempt: AttemptId) -> PathBuf {
    worker.data.join("started").join(format!("{attempt}.json"))
}

fn bundle_copy(worker: &Worker, attempt: AttemptId) -> PathBuf {
    worker.data.join("bundles").join(format!("{attempt}.bundle"))
}

async fn run_attempt(worker: &Arc<Worker>, order: &AssignOrder, stop_order: watch::Receiver<bool>) {
    let attempt = order.attempt;
    let source = order.spec.source.as_ref();
    let folder = folder(worker, attempt);
    let log = LogSink::start(worker.api.clone(), attempt);
    let (started, deadline) = match begin(worker, order, &log, &stop_order).await {
        Ok(begun) => begun,
        Err(unstarted) => {
            log.flush().await;
            let cleanup = clean_up(worker, attempt, source, Ok(())).await;
            match unstarted {
                Unstarted::Report(exit) => _ = report(worker, attempt, exit, cleanup).await,
                Unstarted::Known if cleanup == CleanupOutcome::Clean => {}
                Unstarted::Known => _ = report(worker, attempt, ExitStatus::NotStarted, cleanup).await,
            }
            return;
        }
    };

    let mut lease = Lease::keep(Arc::clone(worker), order, deadline, stop_order);
    let (exit, stopped) = match spawn(worker, order, &folder) {
        Ok((child, marker)) => {
            let ended = supervise(worker, attempt, &started, child, &mut lease, &log).await;
            drop(marker);
            ended
        }
        Err(error) => {
            log.write(format!("Fleet could not start {}: {error}.\n", order.spec.command[0]).into_bytes())
                .await;
            (ExitStatus::Code(127), None)
        }
    };
    log.flush().await;

    if stopped.is_none() && !order.spec.artifacts.is_empty() {
        tokio::select! {
            () = return_artifacts(worker, order, &folder) => {}
            () = lease.refused() => {}
        }
    }
    let cleanup = clean_up(worker, attempt, source, stopped.unwrap_or(Ok(()))).await;
    if report(worker, attempt, exit, cleanup).await {
        tracing::info!(%attempt, ?exit, "attempt finished and its result was accepted");
    }
}

/// Why an attempt ends before its command runs.
enum Unstarted {
    /// The service has to hear it.
    Report(ExitStatus),
    /// The service knows. It hears only of a failed cleanup.
    Known,
}

/// Prepares the attempt and asks the service to start it. Returns what a stop has to know, and the
/// local deadline of the lease.
async fn begin(
    worker: &Worker,
    order: &AssignOrder,
    log: &LogSink,
    stop_order: &watch::Receiver<bool>,
) -> Result<(Started, Instant), Unstarted> {
    let attempt = order.attempt;
    prepare(worker, order, &folder(worker, attempt), log)
        .await
        .map_err(Unstarted::Report)?;
    if *stop_order.borrow() {
        return Err(Unstarted::Known);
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
    let started = Started {
        source: order.spec.source.clone(),
        probe: order.probe.clone(),
        baseline,
    };
    if let Err(error) = started.save(worker, attempt).await {
        log.write(format!("The worker could not record the start: {error}.\n").into_bytes())
            .await;
        return Err(Unstarted::Report(ExitStatus::SourceUnavailable));
    }

    worker.hold(attempt).await;
    match start(worker, attempt).await {
        // A stop order that arrived while the start request was on its way back wins.
        Start::Run(deadline) if deadline > Instant::now() && *stop_order.borrow() => Err(Unstarted::Known),
        Start::Run(deadline) if deadline > Instant::now() => Ok((started, deadline)),
        Start::Refused => Err(Unstarted::Known),
        // The service may already treat the attempt as started, so it must hear that the
        // command never ran. An `AtMostOnce` job that needs confirmation is then queued again.
        Start::Run(_) => {
            log.write(
                b"The answer to the start request arrived after the lease ran out, so the worker did not start the command.\n"
                    .to_vec(),
            )
            .await;
            Err(Unstarted::Report(ExitStatus::NotStarted))
        }
        Start::Unreachable => Err(Unstarted::Report(ExitStatus::NotStarted)),
    }
}

/// Removes the attempt's worktree when it has a source, its job folder and its other files.
/// `stopped` is what the stop before it left, if there was one. Any failure is a sentence in the
/// outcome, which opens a quarantine on this machine.
async fn clean_up(
    worker: &Worker,
    attempt: AttemptId,
    source: Option<&SourceRef>,
    stopped: Result<(), String>,
) -> CleanupOutcome {
    let mut left: Vec<String> = stopped.err().into_iter().collect();
    let folder = folder(worker, attempt);
    if let Some(source) = source.cloned() {
        let _cache = worker.cache.lock().await;
        let (caches, worktree) = (worker.data.join("cache"), folder.clone());
        let removed =
            tokio::task::spawn_blocking(move || crate::source::remove_worktree(&caches, &source, &worktree, attempt))
                .await;
        if let Err(error) = removed.map_err(anyhow::Error::from).flatten() {
            left.push(format!("Could not remove the worktree: {error:#}."));
        }
    }
    let gone = |result: std::io::Result<()>| match result {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };
    if let Err(error) = gone(tokio::fs::remove_dir_all(&folder).await) {
        left.push(format!("Could not remove the job folder: {error}."));
    }
    for file in [
        marker_path(worker, attempt),
        bundle_copy(worker, attempt),
        started_path(worker, attempt),
    ] {
        if let Err(error) = gone(tokio::fs::remove_file(&file).await) {
            left.push(format!("Could not remove {}: {error}.", file.display()));
        }
    }
    if left.is_empty() {
        return CleanupOutcome::Clean;
    }
    let reason = left.join(" ");
    tracing::warn!(%attempt, reason, "the cleanup failed");
    CleanupOutcome::Failed { reason }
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
    let bundle = bundle_copy(worker, attempt);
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
    // SAFETY: the closure runs in the child between fork and exec. It makes three system calls,
    // getpid, write and fcntl, which are safe there, on a descriptor that stays open in the parent
    // until the child has started.
    unsafe {
        command.pre_exec(move || {
            // The marker is opened close-on-exec. Clearing that in the child alone keeps it out
            // of every other attempt's commands.
            let fd = BorrowedFd::borrow_raw(marker_fd);
            // The command leads its process group, so its number is the number of the group.
            rustix::io::write(fd, &std::process::id().to_ne_bytes())?;
            rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::empty())?;
            Ok(())
        });
    }
    Ok((command.spawn()?, marker))
}

/// Why a running command must stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Halt {
    /// The job has moved on: the service refused the attempt or ordered the stop.
    MovedOn,
    /// The worker could not renew the lease in time.
    LeaseLost,
}

/// Renews an attempt's lease until it is dropped, whatever else the attempt waits for.
///
/// Only a running command has to stop when the lease runs out here. Once it has ended, a service
/// that was away for longer than the lease may still know the attempt, so renewal goes on until the
/// service refuses it.
struct Lease {
    /// When the lease runs out here. The task drops the sender when the job has moved on.
    deadline: watch::Receiver<Instant>,
    retry: RetryClass,
    task: tokio::task::JoinHandle<()>,
}

impl Lease {
    fn keep(worker: Arc<Worker>, order: &AssignOrder, deadline: Instant, stop_order: watch::Receiver<bool>) -> Lease {
        let (sender, deadline) = watch::channel(deadline);
        let attempt = order.attempt;
        let task = tokio::spawn(async move { renew(&worker, attempt, &sender, stop_order).await });
        Lease {
            deadline,
            retry: order.spec.retry,
            task,
        }
    }

    /// Waits until the job has moved on from the attempt.
    async fn refused(&mut self) {
        while self.deadline.changed().await.is_ok() {}
    }

    /// Waits until a running command must stop. An `AtMostOnce` command runs on after its lease ran
    /// out and reports its result. An attempt that lost its lease is given up, so renewal ends.
    async fn halted(&mut self) -> Halt {
        loop {
            let deadline = *self.deadline.borrow_and_update();
            tokio::select! {
                renewed = self.deadline.changed() => if renewed.is_err() {
                    return Halt::MovedOn;
                },
                () = tokio::time::sleep_until(deadline), if self.retry == RetryClass::Idempotent => {
                    self.task.abort();
                    return Halt::LeaseLost;
                }
            }
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Renews the lease until the service refuses it or orders the stop.
async fn renew(
    worker: &Worker,
    attempt: AttemptId,
    deadline: &watch::Sender<Instant>,
    mut stop_order: watch::Receiver<bool>,
) {
    let every = Duration::from_millis(worker.settings.heartbeat_every.0);
    let mut beat = tokio::time::interval_at(Instant::now() + every, every);
    let mut renewing = true;
    loop {
        tokio::select! {
            _ = beat.tick(), if renewing => {
                let sent = Instant::now();
                let request = worker
                    .api
                    .request(Method::POST, &format!("/attempts/{attempt}/heartbeat"), Duration::ZERO)
                    .timeout(every)
                    .json(&());
                match worker.api.json::<AttemptAnswer>(request).await {
                    Ok(AttemptAnswer::Renewed { lease_until, now }) => {
                        deadline.send_replace(lease_deadline(sent, lease_until, now));
                    }
                    Ok(AttemptAnswer::Refused { refusal: Refusal::LeaseLapsed }) => renewing = false,
                    Ok(answer) => {
                        tracing::info!(%attempt, ?answer, "the service refused the heartbeat");
                        return;
                    }
                    Err(error) => tracing::warn!(%attempt, %error, "could not renew the lease"),
                }
            }
            () = ordered(&mut stop_order) => {
                tracing::info!(%attempt, "the service ordered the stop");
                return;
            }
        }
    }
}

/// Waits for a stop order. The order cannot come any more once its sender is gone.
async fn ordered(stop_order: &mut watch::Receiver<bool>) {
    if stop_order.wait_for(|ordered| *ordered).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Waits until the command has ended and nothing of the attempt is left, or stops the attempt when
/// its lease says so. Returns how the command ended and, after a stop, whether that left nothing.
/// A command stopped for its lease reports `LeaseLost`, because how it ended then is not the job's
/// result. Once it has ended by itself its result stands, however long the service is away.
async fn supervise(
    worker: &Worker,
    attempt: AttemptId,
    started: &Started,
    mut child: tokio::process::Child,
    lease: &mut Lease,
    log: &LogSink,
) -> (ExitStatus, Option<Result<(), String>>) {
    let pumps = [
        child.stdout.take().map(|out| tokio::spawn(pump(out, log.clone()))),
        child.stderr.take().map(|err| tokio::spawn(pump(err, log.clone()))),
    ];
    let ended = tokio::select! {
        status = child.wait() => Ok(match status {
            Ok(status) => exit_status(status),
            Err(error) => {
                tracing::warn!(%attempt, %error, "could not wait for the command");
                ExitStatus::Code(-1)
            }
        }),
        halt = lease.halted() => Err(halt),
    };
    let drained = async {
        while let Err(reason) = nothing_left(worker, attempt, started, Scan::SinceLive).await {
            tracing::debug!(%attempt, reason, "the attempt is not over");
            tokio::time::sleep(Duration::from_millis(worker.settings.observe_every.0)).await;
        }
    };
    let must_stop = match ended {
        Ok(_) => tokio::select! {
            () = drained => false,
            () = lease.refused() => true,
        },
        Err(halt) => {
            tracing::info!(%attempt, ?halt, "the command must stop");
            true
        }
    };
    let stopped = if must_stop {
        Some(match stop(worker, attempt, started).await {
            // On macOS a command that closed its marker file and left the job folder is found
            // only here.
            Ok(()) if tokio::time::timeout(STOP_GRACE, child.wait()).await.is_err() => {
                Err("The command was still running after the stop.".to_owned())
            }
            stopped => stopped,
        })
    } else {
        None
    };
    // Output that is still in a pipe arrives in moments. What a stop left may keep the pipe open.
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        for pump in pumps.into_iter().flatten() {
            let _ = pump.await;
        }
    })
    .await;
    // The job has moved on from a command that it stopped, so any status would be refused.
    (ended.unwrap_or(ExitStatus::LeaseLost), stopped)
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

/// Looks for what is left of the attempt on this machine: a process, or something that the class
/// probe did not find before the start. The error says what it is. A look that failed is an error
/// too, never an empty answer.
async fn nothing_left(worker: &Worker, attempt: AttemptId, started: &Started, scan: Scan) -> Result<(), String> {
    if worker.scan(scan).await?.contains_key(&attempt) {
        return Err("A process of the attempt was still running.".to_owned());
    }
    let Some(probe_command) = &started.probe else {
        return Ok(());
    };
    let found = probe(probe_command, attempt, &worker.data)
        .await
        .map_err(|error| format!("The class probe failed: {error}"))?;
    let left: Vec<&str> = found.difference(&started.baseline).map(String::as_str).collect();
    if left.is_empty() {
        Ok(())
    } else {
        Err(format!("The class probe still found {}.", left.join(", ")))
    }
}

/// Stops the attempt's processes, then looks for what is left of it until [`STOP_GRACE`] is over.
async fn stop(worker: &Worker, attempt: AttemptId, started: &Started) -> Result<(), String> {
    stop_tagged(worker, attempt).await?;
    let patience = Instant::now() + STOP_GRACE;
    loop {
        let left = nothing_left(worker, attempt, started, Scan::Full).await;
        if left.is_ok() || Instant::now() >= patience {
            return left;
        }
        tokio::time::sleep(STOP_POLL).await;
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

/// Stops every process that the scan shows Fleet started for the attempt: a polite signal first,
/// then a forced end after [`STOP_GRACE`]. It touches no other process, not even one whose working
/// folder is inside the job's folder, because Fleet did not start that one.
///
/// Returns `Err` when tagged processes are still running after the forced stop gives up, or when the
/// worker cannot tell.
async fn stop_tagged(worker: &Worker, attempt: AttemptId) -> Result<(), String> {
    stop_tagged_loop(
        attempt,
        STOP_GRACE,
        STOP_POLL,
        || async {
            let mut found = worker.scan(Scan::Full).await?;
            Ok(found.remove(&attempt).map(|tagged| tagged.marked).unwrap_or_default())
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
    ScanFut: std::future::Future<Output = Result<Vec<sysinfo::Pid>, String>>,
    KillFn: FnMut(sysinfo::Pid, rustix::process::Signal),
{
    let started = Instant::now();
    loop {
        let left = match scan().await {
            Ok(marked) if marked.is_empty() => return Ok(()),
            Ok(marked) => {
                let signal = if started.elapsed() < grace {
                    rustix::process::Signal::TERM
                } else {
                    rustix::process::Signal::KILL
                };
                for pid in marked {
                    kill(pid, signal);
                }
                "Tagged processes were still running after the forced stop gave up.".to_owned()
            }
            Err(error) => error,
        };
        if started.elapsed() >= grace * 3 {
            tracing::warn!(%attempt, left, "the forced stop gave up");
            return Err(left);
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
            || async { Ok(vec![sysinfo::Pid::from_u32(42_424)]) },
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
    }

    #[tokio::test]
    async fn stop_tagged_loop_fails_when_it_cannot_see_the_processes() {
        let attempt = AttemptId {
            job: JobId(9),
            fence: Fence(1),
        };
        let result = stop_tagged_loop(
            attempt,
            Duration::from_millis(20),
            Duration::from_millis(5),
            || async { Err("the scan failed".to_owned()) },
            |_pid, _signal| {},
        )
        .await;
        assert_eq!(result, Err("the scan failed".to_owned()));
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
                    match n {
                        0 => Ok(vec![sysinfo::Pid::from_u32(42_425)]),
                        1 => Err("the scan failed once".to_owned()),
                        _ => Ok(Vec::new()),
                    }
                }
            },
            |_pid, _signal| {},
        )
        .await;
        assert_eq!(result, Ok(()));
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
