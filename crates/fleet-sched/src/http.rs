//! The HTTP client the worker and the `fleet` commands use, and how they find the service.
//!
//! The address and token come from flags, then the environment (`FLEET_SERVER`, `FLEET_TOKEN`,
//! `FLEET_TOKEN_FILE`), then `fleet/client.toml` in the user's config folder.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::api::ErrorBody;

/// A request to the service failed. The text is a sentence.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The service answered with an error.
    #[error("{message}")]
    Service {
        /// The HTTP status.
        status: u16,
        /// The status and any safe error detail.
        message: String,
    },
    /// The service could not be reached or the answer broke off.
    #[error("Fleet could not reach the service at {url}: {source}.")]
    Network {
        /// The URL.
        url: String,
        /// What went wrong.
        source: reqwest::Error,
    },
}

impl CallError {
    /// Whether the service answered "not found".
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(self, CallError::Service { status: 404, .. })
    }

    /// Whether the service refused the credential or its role/binding.
    #[must_use]
    pub fn is_auth_refused(&self) -> bool {
        matches!(self, CallError::Service { status: 401 | 403, .. })
    }
}

/// How long a short request may take.
const SHORT: Duration = Duration::from_secs(30);

/// A client for one service.
#[derive(Debug, Clone)]
pub struct Api {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl Api {
    /// A client for the service at `base`, such as `http://build-01:7480`.
    ///
    /// # Panics
    /// Panics if the HTTP client cannot initialize.
    #[must_use]
    pub fn new(base: &str, token: String) -> Api {
        Api {
            base: base.trim_end_matches('/').to_owned(),
            token,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .expect("Fleet could not initialize its HTTP client."),
        }
    }

    /// The service's address.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    /// A request to `/v1{path}`. A long poll passes how long the service may wait.
    pub fn request(&self, method: Method, path: &str, wait: Duration) -> RequestBuilder {
        self.http
            .request(method, format!("{}/v1{path}", self.base))
            .bearer_auth(&self.token)
            .timeout(SHORT + wait)
    }

    /// Sends a request and turns an error status into a [`CallError`].
    ///
    /// # Errors
    ///
    /// Fails when the service is unreachable or answers with an error.
    pub async fn send(&self, request: RequestBuilder) -> Result<Response, CallError> {
        let response = request.send().await.map_err(|source| CallError::Network {
            url: self.base.clone(),
            source,
        })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let message = if status.is_redirection() {
            format!("The service answered with a redirect ({status}).")
        } else if let Ok(ErrorBody { error }) = response.json().await
            && !error.contains(&self.token)
        {
            format!("The service answered {status}. {error}")
        } else {
            format!("The service answered {status}.")
        };
        Err(CallError::Service {
            status: status.as_u16(),
            message,
        })
    }

    /// Sends a request and reads a JSON answer.
    ///
    /// # Errors
    ///
    /// Fails when the service is unreachable, answers with an error, or the answer is not JSON
    /// of the expected shape.
    pub async fn json<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T, CallError> {
        self.send(request)
            .await?
            .json()
            .await
            .map_err(|source| CallError::Network {
                url: self.base.clone(),
                source,
            })
    }

    /// `GET /v1{path}` with a JSON answer.
    ///
    /// # Errors
    ///
    /// See [`Api::json`].
    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, CallError> {
        self.json(self.request(Method::GET, path, Duration::ZERO)).await
    }

    /// `POST /v1{path}` with a JSON body and a JSON answer.
    ///
    /// # Errors
    ///
    /// See [`Api::json`].
    pub async fn post<B: Serialize + ?Sized, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T, CallError> {
        self.json(self.request(Method::POST, path, Duration::ZERO).json(body))
            .await
    }

    /// `POST /v1{path}` with a JSON body and no answer body.
    ///
    /// # Errors
    ///
    /// See [`Api::send`].
    pub async fn post_quiet<B: Serialize + ?Sized>(&self, path: &str, body: &B) -> Result<(), CallError> {
        self.send(self.request(Method::POST, path, Duration::ZERO).json(body))
            .await
            .map(drop)
    }

    /// Streams a file to `PUT /v1{path}`.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be opened or the upload fails.
    pub async fn put_file(&self, path: &str, file: &Path) -> Result<(), CallError> {
        let opened = tokio::fs::File::open(file).await.map_err(|error| CallError::Service {
            status: 0,
            message: format!("Fleet could not open {}: {error}.", file.display()),
        })?;
        let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(opened));
        self.send(self.request(Method::PUT, path, Duration::from_secs(3600)).body(body))
            .await
            .map(drop)
    }
}

impl Api {
    /// Streams `GET /v1{path}` into `file`.
    ///
    /// # Errors
    ///
    /// Fails when the request fails or the file cannot be written.
    pub async fn download(&self, path: &str, file: &Path) -> Result<reqwest::header::HeaderMap, CallError> {
        use futures::StreamExt;
        use tokio::io::AsyncWriteExt;

        let response = self
            .send(self.request(Method::GET, path, Duration::from_secs(3600)))
            .await?;
        let headers = response.headers().clone();
        let local = |error: std::io::Error| CallError::Service {
            status: 0,
            message: format!("Fleet could not write {}: {error}.", file.display()),
        };
        let mut output = tokio::fs::File::create(file).await.map_err(local)?;
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|source| CallError::Network {
                url: self.base.clone(),
                source,
            })?;
            output.write_all(&chunk).await.map_err(local)?;
        }
        output.flush().await.map_err(local)?;
        Ok(headers)
    }
}

/// Where the service is and the token for it.
#[derive(Debug, Clone)]
pub struct Connection {
    /// The service's address.
    pub server: String,
    /// The bearer token.
    pub token: String,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientFile {
    server: Option<String>,
    token_file: Option<PathBuf>,
}

impl Connection {
    /// Finds the service's address and token: flags first, then the environment, then the
    /// config file.
    ///
    /// # Errors
    ///
    /// Fails with a sentence when no address or token can be found.
    pub fn resolve(server: Option<String>, token_file: Option<PathBuf>) -> anyhow::Result<Connection> {
        let config_path = config_file();
        let file: ClientFile = match config_path.as_deref().map(std::fs::read_to_string) {
            Some(Ok(text)) => toml::from_str(&text).map_err(|error| {
                anyhow::anyhow!(
                    "{} is not valid: {error}",
                    config_path
                        .as_deref()
                        .map_or_else(String::new, |path| path.display().to_string())
                )
            })?,
            Some(Err(_)) | None => ClientFile::default(),
        };
        let server = server
            .or_else(|| std::env::var("FLEET_SERVER").ok())
            .or(file.server)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Fleet does not know where the service is. Pass --server, set FLEET_SERVER, or set server in {}.",
                    config_path
                        .as_deref()
                        .map_or_else(|| "fleet/client.toml".to_owned(), |path| path.display().to_string())
                )
            })?;
        let token = match token_file.or_else(|| std::env::var_os("FLEET_TOKEN_FILE").map(PathBuf::from)) {
            Some(path) => crate::service::read_token(&path)?,
            None => match std::env::var("FLEET_TOKEN") {
                Ok(token) if !token.trim().is_empty() => token.trim().to_owned(),
                _ => match file.token_file {
                    Some(path) => crate::service::read_token(&path)?,
                    None => anyhow::bail!(
                        "Fleet has no token for the service. Pass --token-file, set FLEET_TOKEN_FILE or FLEET_TOKEN, or set token_file in the client config file."
                    ),
                },
            },
        };
        Ok(Connection { server, token })
    }

    /// A client for this service.
    #[must_use]
    pub fn api(&self) -> Api {
        Api::new(&self.server, self.token.clone())
    }
}

/// `fleet/client.toml` in `$XDG_CONFIG_HOME`, or in `~/.config` when that is not set.
fn config_file() -> Option<PathBuf> {
    let folder = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(folder.join("fleet").join("client.toml"))
}

/// Whether a status means the service could not be reached at all, so a retry may help.
#[must_use]
pub fn is_transient(error: &CallError) -> bool {
    match error {
        CallError::Network { .. } => true,
        CallError::Service { status, .. } => {
            *status >= StatusCode::INTERNAL_SERVER_ERROR.as_u16() || *status == StatusCode::TOO_MANY_REQUESTS.as_u16()
        }
    }
}
