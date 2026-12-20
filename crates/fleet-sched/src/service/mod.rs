//! `fleet serve`: the scheduler service.
//!
//! One thread owns the [`Scheduler`](crate::core::Scheduler) (see [`owner`]). The HTTP API
//! turns requests into events and reads views. Bundles, logs and artifacts are files in the data
//! folder.

mod log;
mod owner;
mod routes;
mod threads;
mod views;

use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::Router;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use tokio::sync::watch;

use crate::api::ErrorBody;
use crate::config::{Cadence, ClassListing, CredentialSpec, ServiceConfig};
use crate::core::Scheduler;
use crate::core::auth::{self, AccessDenied, Caller, Credential, CredentialSet, HttpMethod, Route, RouteMatch, Token};

pub use log::EventLog;
use owner::Owner;

const UNAUTHORIZED_MESSAGE: &str = "The request has no valid bearer token. Check the token file.";
const FORBIDDEN_MESSAGE: &str = "The credential is not authorized for this request.";

/// Shared state of every request.
#[derive(Debug)]
struct App {
    owner: Owner,
    threads: Option<threads::Broker>,
    data: PathBuf,
    credentials: CredentialSet,
    cadence: Cadence,
    classes: Vec<ClassListing>,
    /// Changes whenever a log line or an artifact manifest is written.
    files: watch::Sender<u64>,
}

/// An error answer. The text is a sentence.
#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> ApiError {
        ApiError {
            status,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::NOT_FOUND, message)
    }

    fn bad_request(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::BAD_REQUEST, message)
    }

    fn unauthorized() -> ApiError {
        ApiError::new(StatusCode::UNAUTHORIZED, UNAUTHORIZED_MESSAGE)
    }

    fn access_denied(caller: &Caller, route: Route, error: &AccessDenied) -> ApiError {
        tracing::warn!(
            credential = %caller.name,
            role = %caller.role(),
            route = ?route,
            reason = %error,
            "access denied"
        );
        ApiError::new(StatusCode::FORBIDDEN, FORBIDDEN_MESSAGE)
    }
}

impl From<AccessDenied> for ApiError {
    fn from(error: AccessDenied) -> ApiError {
        tracing::warn!(reason = %error, "access denied");
        ApiError::new(StatusCode::FORBIDDEN, FORBIDDEN_MESSAGE)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> ApiError {
        tracing::error!(error = %format!("{error:#}"), "request failed");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
    }
}

impl From<std::io::Error> for ApiError {
    fn from(error: std::io::Error) -> ApiError {
        ApiError::from(anyhow::Error::from(error))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, axum::Json(ErrorBody { error: self.message })).into_response()
    }
}

#[derive(Debug)]
struct TickTask(tokio::task::JoinHandle<()>);

impl Drop for TickTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// An assembled scheduler application before the outermost `/v1` default-deny middleware is
/// applied.
///
/// [`serve_on`] does not accept this type directly; call [`PreparedService::protect`] to obtain a
/// [`GuardedService`]. Callers (including behavioural tests) can inspect or extend the router via
/// [`PreparedService::map_router`] before [`PreparedService::protect`] wraps the whole router.
#[derive(Debug)]
pub struct PreparedService {
    app: Arc<App>,
    router: Router,
    lock: std::fs::File,
    tick: TickTask,
}

impl PreparedService {
    /// Transforms the assembled router before [`PreparedService::protect`] applies the outermost
    /// `/v1` default-deny middleware.
    #[must_use]
    pub fn map_router(mut self, transform: impl FnOnce(Router) -> Router) -> Self {
        self.router = transform(self.router);
        self
    }

    /// Applies the single `/v1` authentication and default-deny authorization middleware to the
    /// whole assembled router.
    ///
    /// This is the only constructor for [`GuardedService`]. The default-deny guarantee lives in
    /// this outermost middleware rather than the route builder, so any handler, nested router,
    /// merged router, or fallback attached under `/v1` without an entry in [`Route::ALL`] is
    /// rejected before the handler is ever reached.
    #[must_use]
    pub fn protect(self) -> GuardedService {
        let router = self
            .router
            .layer(middleware::from_fn_with_state(self.app, authorize_v1));
        GuardedService {
            router,
            lock: self.lock,
            tick: self.tick,
        }
    }
}

/// A scheduler application wrapped in the outermost `/v1` default-deny middleware.
///
/// Only [`PreparedService::protect`] constructs this type, and [`serve_on`] requires it, so no
/// unprotected router can be served.
#[derive(Debug)]
pub struct GuardedService {
    router: Router,
    lock: std::fs::File,
    tick: TickTask,
}

/// Builds the scheduler state and base router without yet wrapping it in the outermost `/v1`
/// middleware.
///
/// # Errors
///
/// Fails when the data folder, the credentials, or the event log cannot be used.
pub fn prepare(config: ServiceConfig) -> anyhow::Result<PreparedService> {
    for folder in ["bundles", "logs", "artifacts"] {
        std::fs::create_dir_all(config.data.join(folder))
            .with_context(|| format!("Fleet could not create {}.", config.data.join(folder).display()))?;
    }
    let lock_path = config.data.join("serve.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("Fleet could not open {}.", lock_path.display()))?;
    if rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_err() {
        anyhow::bail!(
            "Another fleet serve already uses the data folder {}. Only one service may own an event log.",
            config.data.display()
        );
    }
    let credentials = load_credentials(&config.credentials)?;
    let log = EventLog::open(&config.data.join("events.sqlite3"))?;
    let owner = Owner::start(Scheduler::new(config.core.clone()), log)?;

    let tick_owner = owner.clone();
    let tick = Duration::from_millis(config.cadence.tick.0);
    let tick_handle = tokio::spawn(async move {
        let mut timer = tokio::time::interval(tick);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            timer.tick().await;
            tick_owner.tick().await;
        }
    });

    let app = Arc::new(App {
        owner,
        threads: config.threads.map(|policy| threads::Broker {
            policy,
            stale_ms: config.core.policy.stale_after.0,
        }),
        data: config.data.clone(),
        credentials,
        cadence: config.cadence,
        classes: config.classes.clone(),
        files: watch::Sender::new(0),
    });
    let router = Router::new()
        .nest("/v1", routes::router())
        .route("/health", axum::routing::get(|| async { "ok" }))
        .with_state(Arc::clone(&app));
    Ok(PreparedService {
        app,
        router,
        lock,
        tick: TickTask(tick_handle),
    })
}

/// Runs the service until the process is stopped.
///
/// # Errors
///
/// Fails when the data folder, the credentials or the event log cannot be used, or the address
/// cannot be bound.
pub async fn serve(config: ServiceConfig) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("Fleet could not listen on {}.", config.listen))?;
    let service = prepare(config)?.protect();
    serve_on(listener, service).await
}

/// Runs a [`GuardedService`] on an already-bound listener until the process is stopped.
///
/// # Errors
///
/// Fails when the listener address cannot be read or the HTTP server exits with an I/O error.
pub async fn serve_on(listener: tokio::net::TcpListener, service: GuardedService) -> anyhow::Result<()> {
    tracing::info!(address = %listener.local_addr()?, "fleet serve is listening");
    let GuardedService { router, lock, tick } = service;
    axum::serve(listener, router).await?;
    // The lock and tick task are held for the life of the service.
    drop(tick);
    drop(lock);
    Ok(())
}

/// Reads every configured credential's token file and builds a validated [`CredentialSet`].
///
/// # Errors
///
/// Fails when a token file cannot be read, is empty, or two credentials share a name or token.
pub fn load_credentials(specs: &[CredentialSpec]) -> anyhow::Result<CredentialSet> {
    let mut loaded = Vec::with_capacity(specs.len());
    for spec in specs {
        let raw = read_token(&spec.token_file)?;
        let token = Token::parse(&raw)?;
        loaded.push(Credential {
            caller: spec.caller.clone(),
            token,
        });
    }
    Ok(CredentialSet::new(loaded)?)
}

/// Reads a bearer token from a file. Surrounding white space is ignored.
///
/// # Errors
///
/// Fails when the file cannot be read or holds no token.
pub fn read_token(path: &std::path::Path) -> anyhow::Result<String> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("Fleet could not read the token file {}.", path.display()))?;
    let token = text.trim();
    if token.is_empty() {
        anyhow::bail!("The token file {} is empty.", path.display());
    }
    Ok(token.to_owned())
}

fn is_v1_path(path: &str) -> bool {
    path == "/v1" || path.starts_with("/v1/")
}

fn to_http_method(method: &Method) -> Option<HttpMethod> {
    match *method {
        Method::GET => Some(HttpMethod::Get),
        Method::POST => Some(HttpMethod::Post),
        Method::PUT => Some(HttpMethod::Put),
        _ => None,
    }
}

async fn authorize_v1(State(app): State<Arc<App>>, mut request: Request, next: Next) -> Response {
    if !is_v1_path(request.uri().path()) {
        return next.run(request).await;
    }

    let raw_bearer = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let (caller, unauth_reason) = match raw_bearer {
        None => (None, "missing-or-malformed-bearer"),
        Some("") => (None, "empty-bearer"),
        Some(token) => match app.credentials.authenticate(token) {
            Some(caller) => (Some(caller.clone()), ""),
            None => (None, "unknown-token"),
        },
    };
    let Some(caller) = caller else {
        tracing::warn!(
            method = %request.method(),
            path = %request.uri().path(),
            reason = unauth_reason,
            "unauthenticated request"
        );
        return ApiError::unauthorized().into_response();
    };

    let relative_pattern = request
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
        .and_then(|pattern| pattern.strip_prefix("/v1"));
    let route_match = relative_pattern.map_or(RouteMatch::NotFound, |pattern| {
        Route::resolve(to_http_method(request.method()), pattern)
    });
    let route = match route_match {
        RouteMatch::Matched(route) => route,
        RouteMatch::MethodNotAllowed => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
        RouteMatch::NotFound => return StatusCode::NOT_FOUND.into_response(),
    };

    if let Err(denied) = auth::check_role(&caller, route) {
        return ApiError::access_denied(&caller, route, &denied).into_response();
    }

    request.extensions_mut().insert(caller);
    next.run(request).await
}
