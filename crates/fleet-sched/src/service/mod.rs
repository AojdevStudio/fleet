//! `fleet serve`: the scheduler service.
//!
//! One thread owns the [`Scheduler`](crate::core::Scheduler) (see [`owner`]). The HTTP API
//! turns requests into events and reads views. Bundles, logs and artifacts are files in the data
//! folder.

mod log;
mod owner;
mod registry;
mod routes;
#[cfg(test)]
mod tests;
mod threads;
pub mod threads_admin;
mod views;

use std::collections::BTreeSet;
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
use registry::ServiceRouter;
pub use registry::{PUBLIC_ENDPOINTS, RegisteredEndpoint, RouteInventoryError};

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

    fn conflict(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::CONFLICT, message)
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

#[cfg(test)]
struct TestRouterTransform(Box<dyn FnOnce(Router) -> Router + Send>);

#[cfg(test)]
impl std::fmt::Debug for TestRouterTransform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TestRouterTransform(<fn>)")
    }
}

/// An assembled scheduler application before route-table verification and the outermost `/v1`
/// default-deny middleware are applied.
///
/// [`serve_on`] does not accept this type directly; call [`PreparedService::protect`] to verify
/// the registered `/v1` route inventory against [`Route::ALL`] and obtain a [`GuardedService`].
/// There is no public way in default builds to pass an arbitrary [`axum::Router`] or attach extra
/// handlers after [`prepare`].
///
/// # Examples
///
/// ```no_run
/// # async fn run(
/// #     listener: tokio::net::TcpListener,
/// #     config: fleet_sched::config::ServiceConfig,
/// # ) -> anyhow::Result<()> {
/// let prepared: fleet_sched::service::PreparedService = fleet_sched::service::prepare(config)?;
/// let guarded = prepared.protect()?;
/// fleet_sched::service::serve_on(listener, guarded).await
/// # }
/// ```
///
/// Production builds do not expose any router-mutation hook:
///
/// ```compile_fail,E0599
/// # fn assert_no_map_router(service: fleet_sched::service::PreparedService) {
/// let _ = service.map_router(|router| router);
/// # }
/// ```
#[derive(Debug)]
pub struct PreparedService {
    app: Arc<App>,
    router: ServiceRouter,
    #[cfg(test)]
    test_router_transform: Option<TestRouterTransform>,
    lock: std::fs::File,
    tick: TickTask,
}

impl PreparedService {
    /// Returns the entire endpoint inventory recorded when the service router was built (every
    /// `/v1` route plus the explicit public allow-list).
    #[must_use]
    pub fn routes(&self) -> BTreeSet<RegisteredEndpoint> {
        self.router.all_endpoints()
    }

    /// Returns the `/v1` endpoints recorded when the service router was built.
    #[must_use]
    pub fn v1_routes(&self) -> BTreeSet<RegisteredEndpoint> {
        self.router.v1_endpoints()
    }

    /// Test-only hook that transforms the materialized [`axum::Router`] before
    /// [`PreparedService::protect`] layers the outermost `/v1` default-deny middleware.
    #[cfg(test)]
    #[must_use]
    fn map_router(mut self, transform: impl FnOnce(Router) -> Router + Send + 'static) -> Self {
        self.test_router_transform = Some(TestRouterTransform(Box::new(transform)));
        self
    }

    /// Test-only helper that registers one more handler through the single [`ServiceRouter::register`]
    /// path so tests can prove [`PreparedService::protect`] rejects unlisted or duplicate routes.
    #[cfg(test)]
    #[must_use]
    fn register_route<H, T>(mut self, method: Method, path: impl Into<String>, handler: H) -> Self
    where
        H: axum::handler::Handler<T, Arc<App>>,
        T: 'static,
    {
        self.router = self.router.register(method, path, handler);
        self
    }

    /// Test-only helper that replaces the recorded router so tests can exercise missing-route errors.
    #[cfg(test)]
    #[must_use]
    fn replace_router(mut self, router: ServiceRouter) -> Self {
        self.router = router;
        self
    }

    /// Validates the entire recorded router inventory against [`Route::ALL`] plus
    /// [`PUBLIC_ENDPOINTS`] and applies the single `/v1` authentication and default-deny
    /// authorization middleware to the whole router.
    ///
    /// This is the only constructor for [`GuardedService`]. Startup fails if any registered
    /// endpoint (under `/v1` or outside `/v1`) is absent from [`Route::ALL`] and
    /// [`PUBLIC_ENDPOINTS`], if any expected entry was not registered, or if a route was
    /// registered twice. The outermost middleware stays on the whole router as a second run-time
    /// default-deny layer.
    ///
    /// # Errors
    ///
    /// Returns [`RouteInventoryError`] when the recorded router inventory does not match
    /// [`Route::ALL`] plus [`PUBLIC_ENDPOINTS`].
    pub fn protect(self) -> Result<GuardedService, RouteInventoryError> {
        self.router.validate_inventory()?;
        let router = self.router.into_axum_router(Arc::clone(&self.app));
        #[cfg(test)]
        let router = match self.test_router_transform {
            Some(transform) => (transform.0)(router),
            None => router,
        };
        // Sole production middleware layering site; wraps the verified router in the outermost
        // `/v1` authentication and default-deny authorization layer.
        #[expect(
            clippy::disallowed_methods,
            reason = "sole production router layering site in PreparedService::protect"
        )]
        let router = router.layer(middleware::from_fn_with_state(self.app, authorize_v1));
        Ok(GuardedService {
            router,
            lock: self.lock,
            tick: self.tick,
        })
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
    let router = routes::register_all(ServiceRouter::new());
    Ok(PreparedService {
        app,
        router,
        #[cfg(test)]
        test_router_transform: None,
        lock,
        tick: TickTask(tick_handle),
    })
}

/// Runs the service until the process is stopped.
///
/// # Errors
///
/// Fails when the data folder, the credentials, the route table, or the event log cannot be used,
/// or the address cannot be bound.
pub async fn serve(config: ServiceConfig) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("Fleet could not listen on {}.", config.listen))?;
    let service = prepare(config)?.protect()?;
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
    // Sole production HTTP serving site; requires a `GuardedService` from `PreparedService::protect`.
    #[expect(
        clippy::disallowed_methods,
        reason = "sole production HTTP serving site in service::serve_on"
    )]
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

fn extract_bearer_token(headers: &axum::http::HeaderMap) -> Result<&str, &'static str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let Some(first) = values.next() else {
        return Err("missing-authorization");
    };
    if values.next().is_some() {
        return Err("multiple-authorization-headers");
    }
    let text = first.to_str().map_err(|_| "non-utf8-authorization")?;
    let Some((scheme, token)) = text.split_once(' ') else {
        return Err("missing-or-malformed-bearer");
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err("wrong-auth-scheme");
    }
    if token.is_empty() {
        return Err("empty-bearer");
    }
    Ok(token)
}

async fn authorize_v1(State(app): State<Arc<App>>, mut request: Request, next: Next) -> Response {
    if !is_v1_path(request.uri().path()) {
        return next.run(request).await;
    }

    let (caller, unauth_reason) = match extract_bearer_token(request.headers()) {
        Err(reason) => (None, reason),
        Ok(token) => match app.credentials.authenticate(token) {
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
