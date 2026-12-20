//! `fleet serve`: the scheduler service.
//!
//! One thread owns the [`Scheduler`](crate::core::Scheduler) (see [`owner`]). The HTTP API
//! turns requests into events and reads views. Bundles, logs and artifacts are files in the data
//! folder.

mod log;
mod owner;
mod routes;
mod threads;
pub mod threads_admin;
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
use crate::config::{Cadence, ClassListing, ServiceConfig};
use crate::core::Scheduler;

pub use log::EventLog;
use owner::Owner;

/// Shared state of every request.
#[derive(Debug)]
struct App {
    owner: Owner,
    threads: Option<threads::Broker>,
    data: PathBuf,
    token: String,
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
/// Fails when the data folder, the token or the event log cannot be used, or the address cannot
/// be bound.
pub async fn serve(config: ServiceConfig) -> anyhow::Result<()> {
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
    let token = read_token(&config.token_file)?;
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
        token,
        cadence: config.cadence,
        classes: config.classes.clone(),
        files: watch::Sender::new(0),
    });
    let router = Router::new()
        .nest(
            "/v1",
            routes::router().layer(middleware::from_fn_with_state(Arc::clone(&app), authorize)),
        )
        .route("/health", axum::routing::get(|| async { "ok" }))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("Fleet could not listen on {}.", config.listen))?;
    tracing::info!(address = %listener.local_addr()?, "fleet serve is listening");
    axum::serve(listener, router).await?;
    // The lock is held for the life of the service.
    drop(lock);
    Ok(())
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

async fn authorize(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let matches = given.is_some_and(|given| {
        given.len() == app.token.len()
            && given
                .bytes()
                .zip(app.token.bytes())
                .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
                == 0
    });
    if matches {
        next.run(request).await
    } else {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "The request has no valid bearer token. Check the token file.",
        )
        .into_response()
    }
}
