//! The HTTP routes under `/v1`.

use std::collections::BTreeSet;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use tokio::time::Instant;

use super::registry::{ServiceRouter, axum_method};
use super::{ApiError, App, views};
use crate::api::{
    self, ArtifactManifest, ArtifactsView, AssignOrder, AttemptAnswer, ClassList, Explanation, FinishedRequest,
    JobView, MachineCapacity, Orders, SubmitRequest, SubmitResponse, WorkerSettings,
};
use crate::core::auth::{self, Caller, Route};
use crate::core::{
    AttemptId, CleanupOutcome, Effect, Event, ExitStatus, Ignored, JobId, JobState, MachineId, Observation, Scheduler,
    Timestamp,
};

type Result<T> = std::result::Result<T, ApiError>;
type AppState = State<Arc<App>>;

/// The longest any long poll waits.
const MAX_WAIT: Duration = Duration::from_secs(600);
/// The most log bytes one answer carries.
const LOG_CHUNK: u64 = 1024 * 1024;

/// Registers every service route through [`ServiceRouter::register`].
///
/// Every variant of [`Route`] maps to its handler here using `route.method()` and `route.path()`,
/// and every registration is recorded in the router's inventory for [`super::PreparedService::protect`]
/// to verify against [`Route::ALL`]. Default-deny authentication and role enforcement live in the
/// outermost middleware applied by [`super::PreparedService::protect`].
pub(super) fn register_all(mut router: ServiceRouter) -> ServiceRouter {
    router = router.register(Method::GET, "/health", || async { "ok" });
    for &route in Route::ALL {
        let method = axum_method(route.method());
        let path = format!("/v1{}", route.path());
        router = match route {
            Route::ThreadsHandle => router.register(method, path, super::threads::handle),
            Route::ThreadsBoard => router.register(method, path, super::threads::board),
            Route::JobsSubmit => router.register(method, path, submit),
            Route::JobsList => router.register(method, path, list_jobs),
            Route::JobGet => router.register(method, path, job),
            Route::JobWait => router.register(method, path, wait_job),
            Route::JobCancel => router.register(method, path, cancel),
            Route::JobResolve => router.register(method, path, resolve),
            Route::QuarantineClear => router.register(method, path, clear_quarantine),
            Route::JobExplain => router.register(method, path, explain),
            Route::JobLogs => router.register(method, path, logs),
            Route::JobArtifacts => router.register(method, path, artifacts),
            Route::JobArtifactFile => router.register(method, path, artifact_file),
            Route::Capacity => router.register(method, path, capacity),
            Route::Classes => router.register(method, path, classes),
            Route::BundlePut => router.register(method, path, put_bundle),
            Route::BundleGet => router.register(method, path, get_bundle),
            Route::WorkerSettings => router.register(method, path, settings),
            Route::WorkerObserve => router.register(method, path, observe),
            Route::WorkerOrders => router.register(method, path, orders),
            Route::AttemptStarted => router.register(method, path, started),
            Route::AttemptHeartbeat => router.register(method, path, heartbeat),
            Route::AttemptFinished => router.register(method, path, finished),
            Route::AttemptLog => router.register(method, path, append_log),
            Route::AttemptArtifactsManifest => router.register(method, path, put_manifest),
            Route::AttemptArtifactFile => router.register(method, path, put_artifact),
        };
    }
    router
}

fn check_machine_access(caller: &Caller, route: Route, machine: &MachineId) -> Result<()> {
    auth::check_access(caller, route, Some(machine)).map_err(|denied| ApiError::access_denied(caller, route, &denied))
}

#[derive(Debug, Deserialize)]
struct WaitQuery {
    #[serde(default)]
    wait_ms: u64,
}

impl WaitQuery {
    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.wait_ms).min(MAX_WAIT)
    }
}

/// Waits until the scheduler or the stored files change, or the deadline passes. Returns false
/// at the deadline.
async fn changed(versions: &mut (watch::Receiver<u64>, watch::Receiver<u64>), deadline: Instant) -> bool {
    tokio::select! {
        result = versions.0.changed() => result.is_ok(),
        result = versions.1.changed() => result.is_ok(),
        () = tokio::time::sleep_until(deadline) => false,
    }
}

fn watch_all(app: &App) -> (watch::Receiver<u64>, watch::Receiver<u64>) {
    let mut version = app.owner.version();
    version.mark_unchanged();
    (version, app.files.subscribe())
}

fn parse_attempt(text: &str) -> Result<AttemptId> {
    text.parse().map_err(|error| ApiError::bad_request(format!("{error}")))
}

async fn job_view(app: &App, id: JobId) -> Result<JobView> {
    app.owner
        .read(move |scheduler, _| scheduler.job(id).map(views::job))
        .await?
        .ok_or_else(|| ApiError::not_found(format!("There is no job {id}.")))
}

async fn submit(State(app): AppState, Json(request): Json<SubmitRequest>) -> Result<Json<SubmitResponse>> {
    let spec = request.spec;
    if spec.key.0.is_empty() || spec.key.0.len() > 200 {
        return Err(ApiError::bad_request(
            "The idempotency key must have 1 to 200 characters.",
        ));
    }
    if spec.command.is_empty() {
        return Err(ApiError::bad_request("The job has no command."));
    }
    if let Some(bad) = spec.artifacts.iter().find(|path| !api::is_relative_path(path)) {
        return Err(ApiError::bad_request(format!(
            "The artifact path {bad} is not allowed. Name a path inside the job's folder, without \".\" or \"..\"."
        )));
    }
    if let Some(source) = &spec.source {
        if !is_commit(&source.commit.0) {
            return Err(ApiError::bad_request(format!(
                "{} is not a commit hash.",
                source.commit
            )));
        }
        if !bundle_path(&app.data, &source.commit.0).exists() {
            return Err(ApiError::bad_request(format!(
                "Upload the bundle for commit {} before you submit the job.",
                source.commit
            )));
        }
    }
    let key = spec.key.clone();
    let applied = app.owner.apply(Event::Submit(spec)).await?;
    for effect in applied.effects {
        match effect {
            Effect::Accepted {
                key: accepted,
                job,
                admission,
            } if accepted == key => return Ok(Json(SubmitResponse { job, admission })),
            Effect::Rejected { key: rejected, reason } if rejected == key => {
                return Err(ApiError::bad_request(reason.to_string()));
            }
            _ => {}
        }
    }
    Err(ApiError::from(anyhow::anyhow!(
        "The scheduler gave no answer to the submission."
    )))
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    #[serde(default)]
    all: bool,
}

async fn list_jobs(State(app): AppState, Query(query): Query<ListQuery>) -> Result<Json<Vec<JobView>>> {
    let jobs = app
        .owner
        .read(move |scheduler, _| {
            let mut views: Vec<JobView> = scheduler.jobs().map(views::job).collect();
            if !query.all {
                let done: Vec<JobId> = views.iter().filter(|view| view.done).map(|view| view.id).collect();
                let keep: BTreeSet<JobId> = done.iter().rev().take(20).copied().collect();
                views.retain(|view| !view.done || keep.contains(&view.id));
            }
            views
        })
        .await?;
    Ok(Json(jobs))
}

async fn job(State(app): AppState, Path(id): Path<u64>) -> Result<Json<JobView>> {
    Ok(Json(job_view(&app, JobId(id)).await?))
}

async fn wait_job(State(app): AppState, Path(id): Path<u64>, Query(query): Query<WaitQuery>) -> Result<Json<JobView>> {
    let deadline = query.deadline();
    let mut versions = watch_all(&app);
    loop {
        let view = job_view(&app, JobId(id)).await?;
        let waiting_on_person = matches!(view.state, JobState::NeedsConfirmation { .. });
        if view.done || waiting_on_person || !changed(&mut versions, deadline).await {
            return Ok(Json(view));
        }
    }
}

async fn cancel(State(app): AppState, Path(id): Path<u64>) -> Result<Json<JobView>> {
    let job = JobId(id);
    let applied = app.owner.apply(Event::Cancel(job)).await?;
    ignored(&applied.effects)?;
    Ok(Json(job_view(&app, job).await?))
}

#[derive(Debug, Deserialize)]
struct ResolveRequest {
    ran: bool,
}

async fn resolve(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(id): Path<u64>,
    Json(request): Json<ResolveRequest>,
) -> Result<Json<JobView>> {
    let job = JobId(id);
    let applied = app.owner.apply(Event::Resolve { job, ran: request.ran }).await?;
    ignored(&applied.effects)?;
    // The statement is a person's word, so the service records the authenticated operator
    // credential name. It records only a statement the scheduler accepted.
    let mut audit = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(app.data.join("resolutions.jsonl"))
        .await?;
    let line = serde_json::json!({ "job": job, "ran": request.ran, "who": caller.name });
    audit.write_all(format!("{line}\n").as_bytes()).await?;
    Ok(Json(job_view(&app, job).await?))
}

async fn clear_quarantine(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path((machine, attempt)): Path<(String, String)>,
) -> Result<Json<MachineCapacity>> {
    let machine = MachineId(machine);
    let attempt = parse_attempt(&attempt)?;
    let applied = app
        .owner
        .apply(Event::ClearQuarantine {
            machine: machine.clone(),
            attempt,
            operator: caller.name.clone(),
        })
        .await?;
    ignored(&applied.effects)?;
    // The committed `Event::ClearQuarantine` in the SQLite event log is the authoritative audit
    // record. The separate `quarantines.jsonl` append is best-effort: log failures instead of
    // returning an error for an already-committed clear.
    let audit_path = app.data.join("quarantines.jsonl");
    let line = serde_json::json!({ "machine": machine, "attempt": attempt, "operator": caller.name });
    match tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&audit_path)
        .await
    {
        Ok(mut audit) => {
            if let Err(error) = audit.write_all(format!("{line}\n").as_bytes()).await {
                tracing::error!(
                    %machine,
                    %attempt,
                    operator = %caller.name,
                    path = %audit_path.display(),
                    %error,
                    "committed quarantine clear could not be appended to quarantines.jsonl"
                );
            }
        }
        Err(error) => {
            tracing::error!(
                %machine,
                %attempt,
                operator = %caller.name,
                path = %audit_path.display(),
                %error,
                "committed quarantine clear could not open quarantines.jsonl"
            );
        }
    }
    let lookup = machine.clone();
    let updated = app
        .owner
        .read(move |scheduler, now| {
            views::capacity(scheduler, now)
                .into_iter()
                .find(|entry| entry.machine == lookup)
                .unwrap_or_else(|| views::unknown_machine_capacity(&lookup, scheduler))
        })
        .await?;
    Ok(Json(updated))
}

/// Turns an `Ignored` effect into an error answer.
fn ignored(effects: &[Effect]) -> Result<()> {
    for effect in effects {
        if let Effect::Ignored(ignored) = effect {
            return Err(match ignored {
                Ignored::UnknownMachine(machine) => ApiError::not_found(format!("There is no machine {machine}.")),
                Ignored::UnknownJob(job) => ApiError::not_found(format!("There is no job {job}.")),
                Ignored::JobEnded(job) => ApiError::new(StatusCode::CONFLICT, format!("Job {job} has already ended.")),
                Ignored::NothingToResolve(job) => {
                    ApiError::new(StatusCode::CONFLICT, format!("Job {job} does not need confirmation."))
                }
                Ignored::NoQuarantine { machine, attempt } => ApiError::new(
                    StatusCode::CONFLICT,
                    format!("Machine {machine} has no open quarantine for attempt {attempt}."),
                ),
            });
        }
    }
    Ok(())
}

async fn explain(State(app): AppState, Path(id): Path<u64>) -> Result<Json<Explanation>> {
    let job = JobId(id);
    app.owner
        .read(move |scheduler, _| views::explain(scheduler, job))
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("There is no job {job}.")))
}

async fn capacity(State(app): AppState) -> Result<Json<Vec<MachineCapacity>>> {
    Ok(Json(app.owner.read(views::capacity).await?))
}

async fn classes(State(app): AppState) -> Json<ClassList> {
    Json(app.classes.clone())
}

#[derive(Debug, Deserialize)]
struct LogQuery {
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    wait_ms: u64,
    attempt: Option<String>,
}

async fn logs(State(app): AppState, Path(id): Path<u64>, Query(query): Query<LogQuery>) -> Result<Response> {
    let job = JobId(id);
    let asked = query.attempt.as_deref().map(parse_attempt).transpose()?;
    if let Some(asked) = asked
        && asked.job != job
    {
        return Err(ApiError::not_found(format!("Job {job} has no attempt {asked}.")));
    }
    let deadline = Instant::now() + Duration::from_millis(query.wait_ms).min(MAX_WAIT);
    let mut versions = watch_all(&app);
    loop {
        let view = job_view(&app, job).await?;
        // A job that waits for a person gets no more output until someone answers, so the
        // answer comes at once, as `wait` gives it.
        let waiting_on_person = matches!(view.state, JobState::NeedsConfirmation { .. });
        let attempt = asked.or(view.attempt);
        let Some(attempt) = attempt else {
            if view.done || !changed(&mut versions, deadline).await {
                return Ok(log_answer(None, query.offset, view.done, Vec::new()));
            }
            continue;
        };
        let superseded = view.attempt.is_some_and(|newest| newest != attempt);
        let done = view.done || superseded;
        let path = log_path(&app.data, attempt);
        let length = tokio::fs::metadata(&path).await.map_or(0, |metadata| metadata.len());
        if query.offset < length {
            let bytes = read_range(&path, query.offset, LOG_CHUNK.min(length - query.offset)).await?;
            let next = query.offset + u64::try_from(bytes.len()).unwrap_or(0);
            return Ok(log_answer(Some(attempt), next, done && next >= length, bytes));
        }
        if done || waiting_on_person || !changed(&mut versions, deadline).await {
            return Ok(log_answer(Some(attempt), query.offset, done, Vec::new()));
        }
    }
}

fn log_answer(attempt: Option<AttemptId>, next: u64, done: bool, bytes: Vec<u8>) -> Response {
    let mut headers = HeaderMap::new();
    let attempt = attempt.map(|attempt| attempt.to_string()).unwrap_or_default();
    for (name, value) in [
        ("x-fleet-attempt", attempt),
        ("x-fleet-next-offset", next.to_string()),
        ("x-fleet-done", done.to_string()),
    ] {
        if let Ok(value) = HeaderValue::from_str(&value) {
            headers.insert(name, value);
        }
    }
    (StatusCode::OK, headers, bytes).into_response()
}

async fn read_range(path: &FsPath, offset: u64, length: u64) -> std::io::Result<Vec<u8>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    let mut bytes = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
    file.take(length).read_to_end(&mut bytes).await?;
    Ok(bytes)
}

/// Where a job's artifacts are, from its state and the stored manifest.
async fn artifacts_view(app: &App, job: JobId) -> Result<ArtifactsView> {
    let view = job_view(app, job).await?;
    if view.spec.artifacts.is_empty() {
        return Ok(ArtifactsView::None);
    }
    let accepted = match view.state {
        JobState::Succeeded { fence }
        | JobState::Failed {
            fence,
            exit: ExitStatus::Code(_) | ExitStatus::Signal(_) | ExitStatus::LeaseLost,
        } => AttemptId { job, fence },
        state if state.is_final() => return Ok(ArtifactsView::None),
        _ => return Ok(ArtifactsView::Pending),
    };
    match tokio::fs::read(manifest_path(&app.data, accepted)).await {
        Ok(bytes) => Ok(ArtifactsView::Ready {
            attempt: accepted,
            manifest: serde_json::from_slice(&bytes).map_err(anyhow::Error::from)?,
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ArtifactsView::Pending),
        Err(error) => Err(error.into()),
    }
}

async fn artifacts(
    State(app): AppState,
    Path(id): Path<u64>,
    Query(query): Query<WaitQuery>,
) -> Result<Json<ArtifactsView>> {
    let deadline = query.deadline();
    let mut versions = watch_all(&app);
    loop {
        let view = artifacts_view(&app, JobId(id)).await?;
        if !matches!(view, ArtifactsView::Pending) || !changed(&mut versions, deadline).await {
            return Ok(Json(view));
        }
    }
}

async fn artifact_file(State(app): AppState, Path((id, index)): Path<(u64, usize)>) -> Result<Response> {
    let ArtifactsView::Ready { attempt, manifest } = artifacts_view(&app, JobId(id)).await? else {
        return Err(ApiError::not_found(format!("Job {id} has no artifacts ready.")));
    };
    let Some(file) = manifest.files.get(index) else {
        return Err(ApiError::not_found(format!("Job {id} has no artifact number {index}.")));
    };
    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(&file.sha256) {
        headers.insert("x-fleet-sha256", value);
    }
    let body = file_body(&artifact_dir(&app.data, attempt).join(index.to_string())).await?;
    Ok((headers, body).into_response())
}

#[derive(Debug, Deserialize)]
struct BundleQuery {
    #[serde(default)]
    complete: bool,
}

async fn put_bundle(
    State(app): AppState,
    Path(commit): Path<String>,
    Query(query): Query<BundleQuery>,
    body: Body,
) -> Result<StatusCode> {
    if !is_commit(&commit) {
        return Err(ApiError::bad_request(format!("{commit} is not a commit hash.")));
    }
    let target = bundle_path(&app.data, &commit);
    let (temporary, _) = receive(&app.data.join("bundles"), body).await?;
    // A complete bundle replaces a thin one. A thin bundle never replaces what is there.
    if query.complete || !target.exists() {
        tokio::fs::rename(&temporary, &target).await?;
    } else {
        tokio::fs::remove_file(&temporary).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn get_bundle(State(app): AppState, Path(commit): Path<String>) -> Result<Body> {
    if !is_commit(&commit) {
        return Err(ApiError::bad_request(format!("{commit} is not a commit hash.")));
    }
    let path = bundle_path(&app.data, &commit);
    if !path.exists() {
        return Err(ApiError::not_found(format!(
            "The service has no bundle for commit {commit}."
        )));
    }
    file_body(&path).await
}

async fn settings(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(machine): Path<String>,
) -> Result<Json<WorkerSettings>> {
    let machine = MachineId(machine);
    check_machine_access(&caller, Route::WorkerSettings, &machine)?;
    let lookup = machine.clone();
    let volumes = app
        .owner
        .read(move |scheduler, _| {
            scheduler.config().machines.get(&lookup).map(|spec| {
                let mut volumes: BTreeSet<_> = spec.limits.disk_floors.keys().cloned().collect();
                volumes.insert(spec.work_volume.clone());
                volumes
            })
        })
        .await?
        .ok_or_else(|| ApiError::not_found(format!("There is no machine {machine} in the service's configuration.")))?;
    Ok(Json(WorkerSettings {
        observe_every: app.cadence.observe_every,
        heartbeat_every: app.cadence.heartbeat_every,
        volumes,
    }))
}

async fn observe(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(machine): Path<String>,
    Json(observation): Json<Observation>,
) -> Result<StatusCode> {
    let machine = MachineId(machine);
    check_machine_access(&caller, Route::WorkerObserve, &machine)?;
    let applied = app.owner.apply(Event::Observe(machine, observation)).await?;
    ignored(&applied.effects)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct OrdersQuery {
    #[serde(default)]
    wait_ms: u64,
    /// Attempts the worker already holds, as `job.fence` joined by commas.
    #[serde(default)]
    have: String,
    /// Attempts the worker is already stopping, in the same form.
    #[serde(default)]
    stopping: String,
}

fn attempt_list(text: &str) -> Result<BTreeSet<AttemptId>> {
    text.split(',')
        .filter(|part| !part.is_empty())
        .map(parse_attempt)
        .collect()
}

async fn orders(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(machine): Path<String>,
    Query(query): Query<OrdersQuery>,
) -> Result<Json<Orders>> {
    let machine = MachineId(machine);
    check_machine_access(&caller, Route::WorkerOrders, &machine)?;
    let have = attempt_list(&query.have)?;
    let stopping = attempt_list(&query.stopping)?;
    let deadline = Instant::now() + Duration::from_millis(query.wait_ms).min(MAX_WAIT);
    let mut versions = watch_all(&app);
    loop {
        let lookup = machine.clone();
        let (known, told) = (have.clone(), stopping.clone());
        let (assign, stop) = app
            .owner
            .read(move |scheduler, _| {
                let assign = assignments(scheduler, &lookup, &known)?;
                let mut stop = scheduler.stops(&lookup);
                stop.retain(|attempt| !told.contains(attempt));
                Some((assign, stop))
            })
            .await?
            .ok_or_else(|| {
                ApiError::not_found(format!("There is no machine {machine} in the service's configuration."))
            })?;
        if !stop.is_empty() || !assign.is_empty() || !changed(&mut versions, deadline).await {
            return Ok(Json(Orders { assign, stop }));
        }
    }
}

/// The attempts assigned to `machine` that have not started and that the worker does not hold.
/// Orders come from the state, not from stored effects, so a restart loses none.
fn assignments(scheduler: &Scheduler, machine: &MachineId, have: &BTreeSet<AttemptId>) -> Option<Vec<AssignOrder>> {
    scheduler.config().machines.get(machine)?;
    Some(
        scheduler
            .jobs()
            .filter_map(|record| match &record.state {
                JobState::Leased { machine: on, fence, .. } if on == machine => {
                    let attempt = AttemptId {
                        job: record.id,
                        fence: *fence,
                    };
                    (!have.contains(&attempt)).then(|| AssignOrder {
                        attempt,
                        spec: record.spec.clone(),
                        probe: record.class.probe.clone(),
                    })
                }
                _ => None,
            })
            .collect(),
    )
}

async fn attempt_event(app: &App, attempt: AttemptId, event: Event) -> Result<Json<AttemptAnswer>> {
    let applied = app.owner.apply(event).await?;
    answer(attempt, &applied.effects, applied.at)
        .map(Json)
        .ok_or_else(|| ApiError::from(anyhow::anyhow!("The scheduler gave no answer about attempt {attempt}.")))
}

fn answer(attempt: AttemptId, effects: &[Effect], now: Timestamp) -> Option<AttemptAnswer> {
    effects.iter().find_map(|effect| match effect {
        Effect::StartAccepted {
            attempt: answered,
            lease_until,
        } if *answered == attempt => Some(AttemptAnswer::Run {
            lease_until: *lease_until,
            now,
        }),
        Effect::LeaseRenewed {
            attempt: answered,
            lease_until,
        } if *answered == attempt => Some(AttemptAnswer::Renewed {
            lease_until: *lease_until,
            now,
        }),
        Effect::ResultAccepted {
            attempt: answered,
            outcome,
        } if *answered == attempt => Some(AttemptAnswer::Accepted { outcome: *outcome }),
        Effect::Requeued { job, .. } if *job == attempt.job => Some(AttemptAnswer::Requeued),
        Effect::Refused {
            attempt: answered,
            refusal,
        } if *answered == attempt => Some(AttemptAnswer::Refused { refusal: *refusal }),
        _ => None,
    })
}

async fn started(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(attempt): Path<String>,
) -> Result<Json<AttemptAnswer>> {
    let attempt = parse_attempt(&attempt)?;
    require_attempt_owner(&app, &caller, Route::AttemptStarted, attempt).await?;
    attempt_event(&app, attempt, Event::Started(attempt)).await
}

async fn heartbeat(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(attempt): Path<String>,
) -> Result<Json<AttemptAnswer>> {
    let attempt = parse_attempt(&attempt)?;
    require_attempt_owner(&app, &caller, Route::AttemptHeartbeat, attempt).await?;
    attempt_event(&app, attempt, Event::Heartbeat(attempt)).await
}

async fn finished(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(attempt): Path<String>,
    Json(request): Json<FinishedRequest>,
) -> Result<Json<AttemptAnswer>> {
    let attempt = parse_attempt(&attempt)?;
    require_attempt_owner(&app, &caller, Route::AttemptFinished, attempt).await?;
    let cleanup = CleanupOutcome::resolve_wire(request.exit, request.cleanup);
    attempt_event(
        &app,
        attempt,
        Event::Finished {
            attempt,
            exit: request.exit,
            cleanup,
        },
    )
    .await
}

/// Checks that the attempt exists and is assigned to the machine bound to `caller`.
async fn require_attempt_owner(app: &App, caller: &Caller, route: Route, attempt: AttemptId) -> Result<()> {
    let assigned = app
        .owner
        .read(move |scheduler, _| scheduler.attempt_machine(attempt).cloned())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("There is no attempt {attempt}.")))?;
    check_machine_access(caller, route, &assigned)?;
    Ok(())
}

async fn append_log(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(attempt): Path<String>,
    body: Bytes,
) -> Result<StatusCode> {
    let attempt = parse_attempt(&attempt)?;
    require_attempt_owner(&app, &caller, Route::AttemptLog, attempt).await?;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path(&app.data, attempt))
        .await?;
    file.write_all(&body).await?;
    file.flush().await?;
    app.files.send_modify(|version| *version += 1);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct ArtifactQuery {
    sha256: String,
}

async fn put_artifact(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path((attempt, index)): Path<(String, usize)>,
    Query(query): Query<ArtifactQuery>,
    body: Body,
) -> Result<StatusCode> {
    let attempt = parse_attempt(&attempt)?;
    require_attempt_owner(&app, &caller, Route::AttemptArtifactFile, attempt).await?;
    let folder = artifact_dir(&app.data, attempt);
    tokio::fs::create_dir_all(&folder).await?;
    let (temporary, digest) = receive(&folder, body).await?;
    if digest != query.sha256 {
        tokio::fs::remove_file(&temporary).await?;
        return Err(ApiError::bad_request(format!(
            "Artifact {index} of attempt {attempt} arrived with SHA-256 {digest}, and the worker sent {}.",
            query.sha256
        )));
    }
    tokio::fs::rename(&temporary, folder.join(index.to_string())).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_manifest(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(attempt): Path<String>,
    Json(manifest): Json<ArtifactManifest>,
) -> Result<StatusCode> {
    let attempt = parse_attempt(&attempt)?;
    require_attempt_owner(&app, &caller, Route::AttemptArtifactsManifest, attempt).await?;
    let folder = artifact_dir(&app.data, attempt);
    for (index, file) in manifest.files.iter().enumerate() {
        let size = tokio::fs::metadata(folder.join(index.to_string()))
            .await
            .map(|metadata| metadata.len())
            .ok();
        if size != Some(file.size) {
            return Err(ApiError::bad_request(format!(
                "Artifact {index} ({}) of attempt {attempt} was not uploaded in full.",
                file.path
            )));
        }
    }
    tokio::fs::create_dir_all(&folder).await?;
    let temporary = folder.join("manifest.json.part");
    tokio::fs::write(&temporary, serde_json::to_vec(&manifest).map_err(anyhow::Error::from)?).await?;
    tokio::fs::rename(&temporary, manifest_path(&app.data, attempt)).await?;
    app.files.send_modify(|version| *version += 1);
    Ok(StatusCode::NO_CONTENT)
}

/// Streams a request body into a new file in `folder`. Returns the file and its SHA-256.
async fn receive(folder: &FsPath, body: Body) -> Result<(PathBuf, String)> {
    let temporary = folder.join(format!("upload-{}.part", uuid::Uuid::new_v4()));
    let mut file = tokio::fs::File::create(&temporary).await?;
    let mut hasher = Sha256::new();
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => {
                drop(file);
                tokio::fs::remove_file(&temporary).await?;
                return Err(ApiError::bad_request(format!("The upload broke off: {error}.")));
            }
        };
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.sync_all().await?;
    Ok((temporary, hex::encode(hasher.finalize())))
}

async fn file_body(path: &FsPath) -> Result<Body> {
    let file = tokio::fs::File::open(path).await?;
    Ok(Body::from_stream(tokio_util::io::ReaderStream::new(file)))
}

fn bundle_path(data: &FsPath, commit: &str) -> PathBuf {
    data.join("bundles").join(format!("{commit}.bundle"))
}

fn log_path(data: &FsPath, attempt: AttemptId) -> PathBuf {
    data.join("logs").join(format!("{attempt}.log"))
}

fn artifact_dir(data: &FsPath, attempt: AttemptId) -> PathBuf {
    data.join("artifacts").join(attempt.to_string())
}

fn manifest_path(data: &FsPath, attempt: AttemptId) -> PathBuf {
    artifact_dir(data, attempt).join("manifest.json")
}

fn is_commit(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}
