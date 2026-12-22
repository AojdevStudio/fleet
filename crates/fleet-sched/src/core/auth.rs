//! Role-scoped credentials and the `/v1` route authorization table.
//!
//! Every `/v1` route is a variant of [`Route`], and [`Route::required_role`] is the single
//! exhaustive table that maps each route to its required [`Role`]. A worker credential is always
//! bound to one [`MachineId`]; a non-worker credential cannot carry a machine binding.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::ids::{MachineId, Principal};

/// The privilege role a credential holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// Submits and reads jobs, reads capacity/classes, uploads source bundles, and calls thread routes.
    Client,
    /// Reports machine observations, polls orders, downloads source bundles, and drives attempts.
    Worker,
    /// Resolves `NeedsConfirmation` jobs and performs operator overrides.
    Operator,
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Role::Client => "client",
            Role::Worker => "worker",
            Role::Operator => "operator",
        })
    }
}

/// A credential's role and binding. A worker without a machine and a non-worker with a machine
/// cannot be constructed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Grant {
    /// Client access across client routes.
    Client,
    /// Worker access bound to one machine.
    Worker {
        /// The only machine this worker credential may act for.
        machine: MachineId,
    },
    /// Operator access across operator routes.
    Operator,
}

impl Grant {
    /// The role this grant confers.
    #[must_use]
    pub const fn role(&self) -> Role {
        match self {
            Grant::Client => Role::Client,
            Grant::Worker { .. } => Role::Worker,
            Grant::Operator => Role::Operator,
        }
    }

    /// The bound machine, when this is a worker grant.
    #[must_use]
    pub fn machine(&self) -> Option<&MachineId> {
        match self {
            Grant::Worker { machine } => Some(machine),
            Grant::Client | Grant::Operator => None,
        }
    }
}

/// The authenticated caller identity, without its secret token.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Caller {
    /// The credential's configured name. Recorded as the operator name on resolutions.
    pub name: Principal,
    /// The caller's role and optional worker machine binding.
    pub grant: Grant,
}

impl Caller {
    /// The caller's role.
    #[must_use]
    pub const fn role(&self) -> Role {
        self.grant.role()
    }

    /// The caller's bound machine, if it is a worker.
    #[must_use]
    pub fn machine(&self) -> Option<&MachineId> {
        self.grant.machine()
    }
}

/// A non-empty bearer token. Its `Debug` output is redacted so secrets are never logged.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// Parses a token after trimming surrounding whitespace. Rejects empty input.
    ///
    /// # Errors
    ///
    /// Returns [`AuthError::EmptyToken`] when the trimmed text is empty.
    pub fn parse(raw: &str) -> Result<Token, AuthError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(AuthError::EmptyToken);
        }
        Ok(Token(trimmed.to_owned()))
    }

    /// Compares `candidate` against this token in constant time over the token's bytes.
    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        ct_eq(self.0.as_bytes(), candidate.as_bytes())
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// One loaded credential: caller identity plus secret token.
#[derive(Debug, Clone)]
pub struct Credential {
    /// Who this credential identifies and what role/binding it grants.
    pub caller: Caller,
    /// The bearer secret.
    pub token: Token,
}

/// Why a credential or credential set could not be constructed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// A token file or string held no non-whitespace characters.
    #[error("The token is empty.")]
    EmptyToken,
    /// No credentials were configured at all.
    #[error("Configure at least one credential or a legacy token_file.")]
    NoCredentials,
    /// Two credentials shared the same name.
    #[error("Two credentials share the name {0}.")]
    DuplicateName(Principal),
    /// Two credentials carried the same secret token.
    #[error("Credentials {first} and {second} have the same token. Each credential must have its own token.")]
    DuplicateToken {
        /// The earlier credential name.
        first: Principal,
        /// The later credential name.
        second: Principal,
    },
}

/// Every credential accepted by one scheduler instance.
#[derive(Debug, Clone)]
pub struct CredentialSet {
    credentials: Vec<Credential>,
}

impl CredentialSet {
    /// Builds a validated set of credentials with unique names and unique secret tokens.
    ///
    /// # Errors
    ///
    /// Fails when the list is empty, two entries share a name, or two entries hold the same token.
    pub fn new(credentials: Vec<Credential>) -> Result<CredentialSet, AuthError> {
        if credentials.is_empty() {
            return Err(AuthError::NoCredentials);
        }
        let mut names = BTreeSet::new();
        for (index, credential) in credentials.iter().enumerate() {
            if !names.insert(&credential.caller.name) {
                return Err(AuthError::DuplicateName(credential.caller.name.clone()));
            }
            for earlier in &credentials[..index] {
                if ct_eq(earlier.token.0.as_bytes(), credential.token.0.as_bytes()) {
                    return Err(AuthError::DuplicateToken {
                        first: earlier.caller.name.clone(),
                        second: credential.caller.name.clone(),
                    });
                }
            }
        }
        Ok(CredentialSet { credentials })
    }

    /// Authenticates a bearer token in constant time per credential without short-circuiting on
    /// match. Returns the matching caller identity, or `None` when unknown or empty.
    #[must_use]
    pub fn authenticate(&self, bearer: &str) -> Option<&Caller> {
        if bearer.is_empty() {
            return None;
        }
        let mut matched = None;
        for credential in &self.credentials {
            if credential.token.matches(bearer) {
                matched = Some(&credential.caller);
            }
        }
        matched
    }

    /// Number of loaded credentials.
    #[must_use]
    pub fn len(&self) -> usize {
        self.credentials.len()
    }

    /// Whether the set has no credentials.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.credentials.is_empty()
    }
}

/// HTTP methods used by `/v1` routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HttpMethod {
    /// `GET`
    Get,
    /// `POST`
    Post,
    /// `PUT`
    Put,
}

impl fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            HttpMethod::Put => "PUT",
        })
    }
}

/// Result of resolving an HTTP method and `/v1`-relative matched route pattern against [`Route::ALL`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteMatch {
    /// Exact `(method, path)` entry in the route table.
    Matched(Route),
    /// The path pattern exists in the route table, but not for this HTTP method (`405`).
    MethodNotAllowed,
    /// No route in the table owns this path pattern (`404`).
    NotFound,
}

/// Whether a route also binds the caller to a specific machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RouteBinding {
    /// Role check only.
    None,
    /// Worker credential's bound machine must match `{machine}` in the path.
    WorkerMachine,
    /// Worker credential's bound machine must match the machine assigned to `{attempt}`.
    AttemptMachine,
}

/// Every route mounted under `/v1`.
///
/// The HTTP router mounts strictly the entries in [`Route::ALL`], so adding a route forces an
/// entry in [`Route::required_role`] and [`Route::binding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Route {
    /// `POST /v1/threads`
    ThreadsHandle,
    /// `GET /v1/threads`
    ThreadsBoard,
    /// `POST /v1/jobs`
    JobsSubmit,
    /// `GET /v1/jobs`
    JobsList,
    /// `GET /v1/jobs/{id}`
    JobGet,
    /// `GET /v1/jobs/{id}/wait`
    JobWait,
    /// `POST /v1/jobs/{id}/cancel`
    JobCancel,
    /// `POST /v1/jobs/{id}/resolve`
    JobResolve,
    /// `POST /v1/machines/{machine}/quarantines/{attempt}/clear`
    QuarantineClear,
    /// `GET /v1/jobs/{id}/explain`
    JobExplain,
    /// `GET /v1/jobs/{id}/logs`
    JobLogs,
    /// `GET /v1/jobs/{id}/artifacts`
    JobArtifacts,
    /// `GET /v1/jobs/{id}/artifacts/{index}`
    JobArtifactFile,
    /// `GET /v1/capacity`
    Capacity,
    /// `GET /v1/classes`
    Classes,
    /// `PUT /v1/bundles/{commit}`
    BundlePut,
    /// `GET /v1/bundles/{commit}`
    BundleGet,
    /// `GET /v1/workers/{machine}/settings`
    WorkerSettings,
    /// `POST /v1/workers/{machine}/observe`
    WorkerObserve,
    /// `GET /v1/workers/{machine}/orders`
    WorkerOrders,
    /// `POST /v1/attempts/{attempt}/started`
    AttemptStarted,
    /// `POST /v1/attempts/{attempt}/heartbeat`
    AttemptHeartbeat,
    /// `POST /v1/attempts/{attempt}/finished`
    AttemptFinished,
    /// `POST /v1/attempts/{attempt}/log`
    AttemptLog,
    /// `POST /v1/attempts/{attempt}/artifacts`
    AttemptArtifactsManifest,
    /// `PUT /v1/attempts/{attempt}/artifacts/{index}`
    AttemptArtifactFile,
}

impl Route {
    /// Every route mounted under `/v1`.
    pub const ALL: &'static [Route] = &[
        Route::ThreadsHandle,
        Route::ThreadsBoard,
        Route::JobsSubmit,
        Route::JobsList,
        Route::JobGet,
        Route::JobWait,
        Route::JobCancel,
        Route::JobResolve,
        Route::QuarantineClear,
        Route::JobExplain,
        Route::JobLogs,
        Route::JobArtifacts,
        Route::JobArtifactFile,
        Route::Capacity,
        Route::Classes,
        Route::BundlePut,
        Route::BundleGet,
        Route::WorkerSettings,
        Route::WorkerObserve,
        Route::WorkerOrders,
        Route::AttemptStarted,
        Route::AttemptHeartbeat,
        Route::AttemptFinished,
        Route::AttemptLog,
        Route::AttemptArtifactsManifest,
        Route::AttemptArtifactFile,
    ];

    /// The single authoritative route-to-role table. Every `/v1` route requires exactly one role.
    #[must_use]
    pub const fn required_role(self) -> Role {
        match self {
            Route::ThreadsHandle
            | Route::ThreadsBoard
            | Route::JobsSubmit
            | Route::JobsList
            | Route::JobGet
            | Route::JobWait
            | Route::JobCancel
            | Route::JobExplain
            | Route::JobLogs
            | Route::JobArtifacts
            | Route::JobArtifactFile
            | Route::Capacity
            | Route::Classes
            | Route::BundlePut => Role::Client,
            Route::BundleGet
            | Route::WorkerSettings
            | Route::WorkerObserve
            | Route::WorkerOrders
            | Route::AttemptStarted
            | Route::AttemptHeartbeat
            | Route::AttemptFinished
            | Route::AttemptLog
            | Route::AttemptArtifactsManifest
            | Route::AttemptArtifactFile => Role::Worker,
            Route::JobResolve | Route::QuarantineClear => Role::Operator,
        }
    }

    /// HTTP method for this route.
    #[must_use]
    pub const fn method(self) -> HttpMethod {
        match self {
            Route::ThreadsHandle
            | Route::JobsSubmit
            | Route::JobCancel
            | Route::JobResolve
            | Route::QuarantineClear
            | Route::WorkerObserve
            | Route::AttemptStarted
            | Route::AttemptHeartbeat
            | Route::AttemptFinished
            | Route::AttemptLog
            | Route::AttemptArtifactsManifest => HttpMethod::Post,
            Route::ThreadsBoard
            | Route::JobsList
            | Route::JobGet
            | Route::JobWait
            | Route::JobExplain
            | Route::JobLogs
            | Route::JobArtifacts
            | Route::JobArtifactFile
            | Route::Capacity
            | Route::Classes
            | Route::BundleGet
            | Route::WorkerSettings
            | Route::WorkerOrders => HttpMethod::Get,
            Route::BundlePut | Route::AttemptArtifactFile => HttpMethod::Put,
        }
    }

    /// Path pattern under `/v1`.
    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Route::ThreadsHandle | Route::ThreadsBoard => "/threads",
            Route::JobsSubmit | Route::JobsList => "/jobs",
            Route::JobGet => "/jobs/{id}",
            Route::JobWait => "/jobs/{id}/wait",
            Route::JobCancel => "/jobs/{id}/cancel",
            Route::JobResolve => "/jobs/{id}/resolve",
            Route::QuarantineClear => "/machines/{machine}/quarantines/{attempt}/clear",
            Route::JobExplain => "/jobs/{id}/explain",
            Route::JobLogs => "/jobs/{id}/logs",
            Route::JobArtifacts => "/jobs/{id}/artifacts",
            Route::JobArtifactFile => "/jobs/{id}/artifacts/{index}",
            Route::Capacity => "/capacity",
            Route::Classes => "/classes",
            Route::BundlePut | Route::BundleGet => "/bundles/{commit}",
            Route::WorkerSettings => "/workers/{machine}/settings",
            Route::WorkerObserve => "/workers/{machine}/observe",
            Route::WorkerOrders => "/workers/{machine}/orders",
            Route::AttemptStarted => "/attempts/{attempt}/started",
            Route::AttemptHeartbeat => "/attempts/{attempt}/heartbeat",
            Route::AttemptFinished => "/attempts/{attempt}/finished",
            Route::AttemptLog => "/attempts/{attempt}/log",
            Route::AttemptArtifactsManifest => "/attempts/{attempt}/artifacts",
            Route::AttemptArtifactFile => "/attempts/{attempt}/artifacts/{index}",
        }
    }

    /// Resolves an HTTP method and `/v1`-relative matched route pattern against [`Route::ALL`].
    ///
    /// Pass `None` for HTTP methods not in [`HttpMethod`] (such as `DELETE` or `PATCH`): a known
    /// path returns [`RouteMatch::MethodNotAllowed`], and any other path returns
    /// [`RouteMatch::NotFound`].
    #[must_use]
    pub fn resolve(method: Option<HttpMethod>, path: &str) -> RouteMatch {
        let mut path_exists = false;
        for &route in Route::ALL {
            if route.path() == path {
                path_exists = true;
                if method == Some(route.method()) {
                    return RouteMatch::Matched(route);
                }
            }
        }
        if path_exists {
            RouteMatch::MethodNotAllowed
        } else {
            RouteMatch::NotFound
        }
    }

    /// Machine binding requirement for this route.
    #[must_use]
    pub const fn binding(self) -> RouteBinding {
        match self {
            Route::WorkerSettings | Route::WorkerObserve | Route::WorkerOrders => RouteBinding::WorkerMachine,
            Route::AttemptStarted
            | Route::AttemptHeartbeat
            | Route::AttemptFinished
            | Route::AttemptLog
            | Route::AttemptArtifactsManifest
            | Route::AttemptArtifactFile => RouteBinding::AttemptMachine,
            Route::ThreadsHandle
            | Route::ThreadsBoard
            | Route::JobsSubmit
            | Route::JobsList
            | Route::JobGet
            | Route::JobWait
            | Route::JobCancel
            | Route::JobResolve
            | Route::QuarantineClear
            | Route::JobExplain
            | Route::JobLogs
            | Route::JobArtifacts
            | Route::JobArtifactFile
            | Route::Capacity
            | Route::Classes
            | Route::BundlePut
            | Route::BundleGet => RouteBinding::None,
        }
    }
}

/// Why an authenticated caller was denied access to a route.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccessDenied {
    /// The credential's role does not match the route's required role.
    #[error("The {actual} credential cannot call this route; it requires the {required} role.")]
    WrongRole {
        /// Role required by the route.
        required: Role,
        /// Role held by the caller.
        actual: Role,
    },
    /// A worker credential tried to act on a machine other than the one it is bound to.
    #[error("Worker credential {name} is bound to machine {bound}, not {target}.")]
    WrongMachine {
        /// Name of the worker credential.
        name: Principal,
        /// Machine the credential is bound to.
        bound: MachineId,
        /// Machine the request targeted.
        target: MachineId,
    },
    /// A machine-bound route had no target machine to verify against.
    #[error("This route requires a bound target machine.")]
    MissingTargetMachine,
}

/// Result of authenticating and authorizing a request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthFailure {
    /// Missing, malformed, empty, or unknown bearer token (`401 Unauthorized`).
    #[error("The request has no valid bearer token. Check the token file.")]
    Unauthenticated,
    /// Authenticated caller lacks the required role or machine binding (`403 Forbidden`).
    #[error("{0}")]
    Forbidden(#[from] AccessDenied),
}

/// Checks only the route's required role against `caller`.
///
/// # Errors
///
/// Returns [`AccessDenied::WrongRole`] when the caller's role differs from `route.required_role()`.
pub fn check_role(caller: &Caller, route: Route) -> Result<(), AccessDenied> {
    let required = route.required_role();
    let actual = caller.role();
    if actual == required {
        Ok(())
    } else {
        Err(AccessDenied::WrongRole { required, actual })
    }
}

/// Checks that `caller` is a worker bound to `target`.
///
/// # Errors
///
/// Returns [`AccessDenied::WrongRole`] if `caller` is not a worker, or
/// [`AccessDenied::WrongMachine`] if `caller` is bound to a different machine.
pub fn check_worker_machine(caller: &Caller, target: &MachineId) -> Result<(), AccessDenied> {
    match &caller.grant {
        Grant::Worker { machine } if machine == target => Ok(()),
        Grant::Worker { machine } => Err(AccessDenied::WrongMachine {
            name: caller.name.clone(),
            bound: machine.clone(),
            target: target.clone(),
        }),
        Grant::Client | Grant::Operator => Err(AccessDenied::WrongRole {
            required: Role::Worker,
            actual: caller.role(),
        }),
    }
}

/// Checks role and machine binding for an already-authenticated caller.
///
/// # Errors
///
/// Returns [`AccessDenied`] if the role does not match or a bound route's target machine does not
/// match the worker's bound machine.
pub fn check_access(caller: &Caller, route: Route, target_machine: Option<&MachineId>) -> Result<(), AccessDenied> {
    check_role(caller, route)?;
    match route.binding() {
        RouteBinding::None => Ok(()),
        RouteBinding::WorkerMachine | RouteBinding::AttemptMachine => match target_machine {
            Some(target) => check_worker_machine(caller, target),
            None => Err(AccessDenied::MissingTargetMachine),
        },
    }
}

/// Full pure authorization check: authenticates `bearer` against `credentials`, then checks the
/// route's required role and machine binding.
///
/// # Errors
///
/// Returns [`AuthFailure::Unauthenticated`] for missing/empty/unknown tokens, or
/// [`AuthFailure::Forbidden`] when the role or machine binding does not match.
pub fn authorize<'a>(
    credentials: &'a CredentialSet,
    bearer: Option<&str>,
    route: Route,
    target_machine: Option<&MachineId>,
) -> Result<&'a Caller, AuthFailure> {
    let caller = bearer
        .and_then(|token| credentials.authenticate(token))
        .ok_or(AuthFailure::Unauthenticated)?;
    check_access(caller, route, target_machine)?;
    Ok(caller)
}

fn ct_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[cfg(test)]
#[path = "auth_props.rs"]
mod props;
