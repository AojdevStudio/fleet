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
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use tokio::sync::watch;

use crate::api::ErrorBody;
use crate::config::{Cadence, ClassListing, CredentialSpec, ServiceConfig};
use crate::core::Scheduler;
use crate::core::auth::{AccessDenied, AuthFailure, Credential, CredentialSet, Token};

pub use log::EventLog;
use owner::Owner;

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

    fn forbidden(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::FORBIDDEN, message)
    }
}

impl From<AccessDenied> for ApiError {
    fn from(error: AccessDenied) -> ApiError {
        ApiError::forbidden(error.to_string())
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
    serve_on(listener, config).await
}

/// Runs the service on an already-bound listener until the process is stopped.
///
/// # Errors
///
/// Fails when the data folder, the credentials or the event log cannot be used.
pub async fn serve_on(listener: tokio::net::TcpListener, config: ServiceConfig) -> anyhow::Result<()> {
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
    tokio::spawn(async move {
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
        .nest(
            "/v1",
            routes::router().layer(middleware::from_fn_with_state(Arc::clone(&app), authenticate)),
        )
        .route("/health", axum::routing::get(|| async { "ok" }))
        .with_state(app);
    tracing::info!(address = %listener.local_addr()?, "fleet serve is listening");
    axum::serve(listener, router).await?;
    // The lock is held for the life of the service.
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

async fn authenticate(State(app): State<Arc<App>>, mut request: Request, next: Next) -> Response {
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let Some(caller) = given.and_then(|token| app.credentials.authenticate(token)).cloned() else {
        return ApiError::new(StatusCode::UNAUTHORIZED, AuthFailure::Unauthenticated.to_string()).into_response();
    };
    request.extensions_mut().insert(caller);
    next.run(request).await
}
