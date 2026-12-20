//! Checked HTTP route registration for the scheduler service.
//!
//! Every handler mounted on the service goes through [`ServiceRouter::register`], which records
//! the registered `(method, path)` pair in an inventory. [`ServiceRouter::validate_inventory`]
//! compares the entire inventory against [`Route::ALL`] plus [`PUBLIC_ENDPOINTS`] before the
//! service can become a [`super::GuardedService`], so any unlisted `/v1` or non-`/v1` route,
//! missing route, or duplicate registration fails startup instead of slipping onto the router.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use axum::Router;
use axum::handler::Handler;
use axum::http::Method;
use axum::routing::{MethodFilter, MethodRouter, on};

use super::App;
use crate::core::auth::{HttpMethod, Route};

/// Explicit, hand-written allow-list of non-`/v1` endpoints permitted on the service router.
///
/// Any registered endpoint outside `/v1` that is not listed here fails
/// [`super::PreparedService::protect`].
pub const PUBLIC_ENDPOINTS: &[(&str, &str)] = &[("GET", "/health")];

/// One HTTP endpoint registered on the service router.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegisteredEndpoint {
    /// Uppercase HTTP method name, such as `"GET"`, `"POST"`, or `"PUT"`.
    pub method: String,
    /// Full route pattern as registered on the router, such as `"/v1/jobs/{id}"`.
    pub path: String,
}

impl RegisteredEndpoint {
    /// Builds an endpoint descriptor for `method` and `path`.
    #[must_use]
    pub fn new(method: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            path: path.into(),
        }
    }
}

impl fmt::Display for RegisteredEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.method, self.path)
    }
}

/// Returned by [`super::PreparedService::protect`] when the registered router inventory does not
/// match [`Route::ALL`] plus [`PUBLIC_ENDPOINTS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteInventoryError {
    /// Registered endpoints absent from [`Route::ALL`] and [`PUBLIC_ENDPOINTS`].
    pub unlisted: BTreeSet<RegisteredEndpoint>,
    /// Entries in [`Route::ALL`] or [`PUBLIC_ENDPOINTS`] that were never registered on the router.
    pub missing: BTreeSet<RegisteredEndpoint>,
    /// Endpoints registered more than once on the router.
    pub duplicates: BTreeSet<RegisteredEndpoint>,
}

impl fmt::Display for RouteInventoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if !self.unlisted.is_empty() {
            parts.push(format!("unlisted: {}", format_endpoints(&self.unlisted)));
        }
        if !self.missing.is_empty() {
            parts.push(format!("missing: {}", format_endpoints(&self.missing)));
        }
        if !self.duplicates.is_empty() {
            parts.push(format!("duplicate: {}", format_endpoints(&self.duplicates)));
        }
        write!(
            f,
            "The service router inventory does not match the role table and public allow-list ({}).",
            parts.join("; ")
        )
    }
}

impl std::error::Error for RouteInventoryError {}

fn format_endpoints(endpoints: &BTreeSet<RegisteredEndpoint>) -> String {
    endpoints.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
}

/// The service's router builder.
///
/// Every route on the service is registered through [`ServiceRouter::register`]. Its inner
/// [`axum::Router`] state is private, so no code outside this module can attach a handler without
/// recording it in the inventory.
#[derive(Debug, Default)]
pub(super) struct ServiceRouter {
    by_path: BTreeMap<String, MethodRouter<Arc<App>>>,
    inventory: BTreeSet<RegisteredEndpoint>,
    duplicates: BTreeSet<RegisteredEndpoint>,
}

impl ServiceRouter {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Registers one `(method, path)` handler and records it in the service's inventory.
    pub(super) fn register<H, T>(mut self, method: Method, path: impl Into<String>, handler: H) -> Self
    where
        H: Handler<T, Arc<App>>,
        T: 'static,
    {
        let path = path.into();
        let entry = RegisteredEndpoint::new(method.as_str(), path.clone());
        if !self.inventory.insert(entry.clone()) {
            self.duplicates.insert(entry);
            return self;
        }
        let Ok(filter) = MethodFilter::try_from(method) else {
            // Extension HTTP methods stay in `inventory` so any unlisted registration still fails
            // `validate_inventory` instead of being dropped silently.
            return self;
        };
        let endpoint = on(filter, handler);
        match self.by_path.remove(&path) {
            Some(existing) => {
                self.by_path.insert(path, existing.merge(endpoint));
            }
            None => {
                self.by_path.insert(path, endpoint);
            }
        }
        self
    }

    /// Every endpoint registered on the service router, including both `/v1` routes and public
    /// routes.
    pub(super) fn all_endpoints(&self) -> BTreeSet<RegisteredEndpoint> {
        self.inventory.clone()
    }

    /// Every registered endpoint that falls under `/v1` or could match `/v1` via a root wildcard.
    pub(super) fn v1_endpoints(&self) -> BTreeSet<RegisteredEndpoint> {
        self.inventory
            .iter()
            .filter(|entry| is_v1_scope(&entry.path))
            .cloned()
            .collect()
    }

    /// Compares the entire recorded router inventory against [`Route::ALL`] plus
    /// [`PUBLIC_ENDPOINTS`] and returns an error if any registration is unlisted (under `/v1` or
    /// outside `/v1`), any expected route is missing, or any route was registered twice.
    pub(super) fn validate_inventory(&self) -> Result<(), RouteInventoryError> {
        let mut expected: BTreeSet<RegisteredEndpoint> = Route::ALL
            .iter()
            .map(|&route| RegisteredEndpoint::new(route.method().to_string(), format!("/v1{}", route.path())))
            .collect();
        for &(method, path) in PUBLIC_ENDPOINTS {
            expected.insert(RegisteredEndpoint::new(method, path));
        }
        let actual = self.all_endpoints();

        let unlisted: BTreeSet<RegisteredEndpoint> = actual.difference(&expected).cloned().collect();
        let missing: BTreeSet<RegisteredEndpoint> = expected.difference(&actual).cloned().collect();
        let duplicates = self.duplicates.clone();

        if unlisted.is_empty() && missing.is_empty() && duplicates.is_empty() {
            Ok(())
        } else {
            Err(RouteInventoryError {
                unlisted,
                missing,
                duplicates,
            })
        }
    }

    /// Materializes the registered routes into an [`axum::Router`] bound to `app`.
    pub(super) fn into_axum_router(self, app: Arc<App>) -> Router {
        let mut router = Router::new();
        for (path, method_router) in self.by_path {
            // Sole production route attachment site; every entry was recorded in `self.inventory`
            // by `ServiceRouter::register` and verified before materialization.
            #[expect(
                clippy::disallowed_methods,
                reason = "sole production route assembly site in ServiceRouter::into_axum_router"
            )]
            {
                router = router.route(&path, method_router);
            }
        }
        router.with_state(app)
    }
}

pub(super) fn axum_method(method: HttpMethod) -> Method {
    match method {
        HttpMethod::Get => Method::GET,
        HttpMethod::Post => Method::POST,
        HttpMethod::Put => Method::PUT,
    }
}

fn is_v1_scope(path: &str) -> bool {
    path == "/v1" || path.starts_with("/v1/") || path.starts_with("/{") || path.starts_with("/*")
}
