//! Service-layer tests for strict `/v1` route registration and the second-layer default-deny
//! middleware.
//!
//! These tests live inside `service` so the test-only hooks (`map_router`, `register_route`,
//! `replace_router`) remain `#[cfg(test)]` and never compile into production builds or binaries.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::{Method, StatusCode};
use axum::routing::get;
use tokio::net::TcpListener;

use super::registry::{RegisteredEndpoint, ServiceRouter, axum_method};
use super::{PreparedService, RouteInventoryError, prepare, serve_on};
use crate::config::ServiceConfig;
use crate::core::auth::Route;

const STANDARD_POLICY: &str = r#"
[policy]
stale_after_ms = 15000
lease_ms = 30000
requeue_margin_ms = 10000
start_within_ms = 120000
aging_interval_ms = 60000
hold_after_ms = 600000
near_best_percent = 20
tick_ms = 1000
observe_every_ms = 3000
heartbeat_every_ms = 5000
"#;

const ROLE_CREDENTIALS: &str = r#"
[[credentials]]
name = "client-ci"
role = "client"
token_file = "client.token"

[[credentials]]
name = "worker-mac"
role = "worker"
machine = "mac-build-01"
token_file = "worker-mac.token"

[[credentials]]
name = "operator-alice"
role = "operator"
token_file = "operator-alice.token"
"#;

const DEFAULT_MACHINES: &str = r#"
[[machines]]
id = "mac-build-01"
os = "macos"
arch = "arm64"
cores = 8
load_knee = 2.0
swap_limit_mib = 1024
work_volume = "/"
speed = 1.0
link_mib_per_s = 100
"#;

fn fixture_config(token_files: &[(&str, &str)]) -> (tempfile::TempDir, ServiceConfig) {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in token_files {
        std::fs::write(dir.path().join(name), format!("{content}\n")).unwrap();
    }
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("classes.toml"),
        dir.path().join("classes.toml"),
    )
    .unwrap();
    let toml_path = dir.path().join("service.toml");
    std::fs::write(
        &toml_path,
        format!(
            r#"
listen = "127.0.0.1:0"
data = "data"
classes = "classes.toml"
{STANDARD_POLICY}
{ROLE_CREDENTIALS}
{DEFAULT_MACHINES}
"#
        ),
    )
    .unwrap();
    let config = ServiceConfig::load(&toml_path).unwrap();
    (dir, config)
}

fn prepare_fixture() -> (tempfile::TempDir, PreparedService) {
    let (dir, config) = fixture_config(&[
        ("client.token", "tok-client-svc-001"),
        ("worker-mac.token", "tok-worker-mac-svc-002"),
        ("operator-alice.token", "tok-op-alice-svc-003"),
    ]);
    let prepared = prepare(config).unwrap();
    (dir, prepared)
}

#[tokio::test]
async fn protect_accepts_exact_production_inventory() {
    let (_dir, prepared) = prepare_fixture();
    assert_eq!(prepared.v1_routes().len(), 25);
    let guarded = prepared.protect();
    assert!(guarded.is_ok(), "production inventory must pass protect(): {guarded:?}");
}

#[tokio::test]
async fn protect_refuses_unlisted_v1_registration() {
    let (_dir, prepared) = prepare_fixture();
    let err = prepared
        .register_route(Method::GET, "/v1/extra", || async { "unlisted" })
        .register_route(Method::DELETE, "/v1/jobs", || async { "unlisted" })
        .register_route(Method::GET, "/{*rest}", || async { "wildcard" })
        .protect()
        .unwrap_err();

    let expected_unlisted = BTreeSet::from([
        RegisteredEndpoint::new("GET", "/v1/extra"),
        RegisteredEndpoint::new("DELETE", "/v1/jobs"),
        RegisteredEndpoint::new("GET", "/{*rest}"),
    ]);
    assert_eq!(
        err,
        RouteInventoryError {
            unlisted: expected_unlisted,
            missing: BTreeSet::new(),
            duplicates: BTreeSet::new(),
        }
    );
    let message = err.to_string();
    assert!(message.contains("GET /v1/extra"), "{message}");
    assert!(message.contains("DELETE /v1/jobs"), "{message}");
    assert!(message.contains("GET /{*rest}"), "{message}");
}

#[tokio::test]
async fn protect_refuses_missing_table_route() {
    let (_dir, prepared) = prepare_fixture();
    let mut incomplete = ServiceRouter::new().register(Method::GET, "/health", || async { "ok" });
    for &route in Route::ALL {
        if route == Route::JobResolve {
            continue;
        }
        incomplete = incomplete.register(axum_method(route.method()), format!("/v1{}", route.path()), || async {
            "stub"
        });
    }

    let err = prepared.replace_router(incomplete).protect().unwrap_err();
    assert_eq!(
        err,
        RouteInventoryError {
            unlisted: BTreeSet::new(),
            missing: BTreeSet::from([RegisteredEndpoint::new("POST", "/v1/jobs/{id}/resolve")]),
            duplicates: BTreeSet::new(),
        }
    );
    assert!(err.to_string().contains("POST /v1/jobs/{id}/resolve"), "{err}");
}

#[tokio::test]
async fn protect_refuses_duplicate_v1_registration() {
    let (_dir, prepared) = prepare_fixture();
    let err = prepared
        .register_route(Method::GET, "/v1/capacity", || async { "duplicate" })
        .protect()
        .unwrap_err();

    assert_eq!(
        err,
        RouteInventoryError {
            unlisted: BTreeSet::new(),
            missing: BTreeSet::new(),
            duplicates: BTreeSet::from([RegisteredEndpoint::new("GET", "/v1/capacity")]),
        }
    );
    assert!(err.to_string().contains("GET /v1/capacity"), "{err}");
}

/// Behavioural proof that the outermost `/v1` middleware is default-deny regardless of how a
/// handler is attached to the router: `.route`, `.nest` under `/v1`, `.merge`, or `.fallback`.
#[tokio::test]
async fn default_deny_blocks_unlisted_v1_handlers_regardless_of_registration() {
    let client_tok = "tok-client-dd-001";
    let worker_mac_tok = "tok-worker-mac-dd-002";
    let op_alice_tok = "tok-op-alice-dd-004";

    let route_hits = Arc::new(AtomicUsize::new(0));
    let nest_direct_hits = Arc::new(AtomicUsize::new(0));
    let nest_sub_hits = Arc::new(AtomicUsize::new(0));
    let merge_hits = Arc::new(AtomicUsize::new(0));
    let fallback_hits = Arc::new(AtomicUsize::new(0));

    let (_dir, config) = fixture_config(&[
        ("client.token", client_tok),
        ("worker-mac.token", worker_mac_tok),
        ("operator-alice.token", op_alice_tok),
    ]);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let service = prepare(config)
        .unwrap()
        .map_router({
            let route_hits = Arc::clone(&route_hits);
            let nest_direct_hits = Arc::clone(&nest_direct_hits);
            let nest_sub_hits = Arc::clone(&nest_sub_hits);
            let merge_hits = Arc::clone(&merge_hits);
            let fallback_hits = Arc::clone(&fallback_hits);
            move |router| {
                router
                    .route(
                        "/v1/extra",
                        get(move || {
                            let route_hits = Arc::clone(&route_hits);
                            async move {
                                route_hits.fetch_add(1, Ordering::SeqCst);
                                "reached-route"
                            }
                        }),
                    )
                    .nest(
                        "/v1",
                        Router::new().route(
                            "/nested-direct",
                            get(move || {
                                let nest_direct_hits = Arc::clone(&nest_direct_hits);
                                async move {
                                    nest_direct_hits.fetch_add(1, Ordering::SeqCst);
                                    "reached-nest-direct"
                                }
                            }),
                        ),
                    )
                    .nest(
                        "/v1/nested",
                        Router::new().route(
                            "/extra",
                            get(move || {
                                let nest_sub_hits = Arc::clone(&nest_sub_hits);
                                async move {
                                    nest_sub_hits.fetch_add(1, Ordering::SeqCst);
                                    "reached-nest-sub"
                                }
                            }),
                        ),
                    )
                    .merge(Router::new().route(
                        "/v1/merged",
                        get(move || {
                            let merge_hits = Arc::clone(&merge_hits);
                            async move {
                                merge_hits.fetch_add(1, Ordering::SeqCst);
                                "reached-merge"
                            }
                        }),
                    ))
                    .fallback(move || {
                        let fallback_hits = Arc::clone(&fallback_hits);
                        async move {
                            fallback_hits.fetch_add(1, Ordering::SeqCst);
                            "reached-fallback"
                        }
                    })
            }
        })
        .protect()
        .unwrap();

    let handle = tokio::spawn(async move {
        let _ = serve_on(listener, service).await;
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let credentials = [
        ("client", client_tok),
        ("operator", op_alice_tok),
        ("worker", worker_mac_tok),
    ];
    let unlisted_targets: [(&str, &str, &Arc<AtomicUsize>); 6] = [
        ("/v1/extra", ".route(/v1/extra)", &route_hits),
        ("/v1/nested-direct", ".nest(/v1, /nested-direct)", &nest_direct_hits),
        ("/v1/nested/extra", ".nest(/v1/nested, /extra)", &nest_sub_hits),
        ("/v1/merged", ".merge(/v1/merged)", &merge_hits),
        (
            "/v1/fallback-probe",
            ".fallback() on /v1/fallback-probe",
            &fallback_hits,
        ),
        ("/v1", ".fallback() on /v1", &fallback_hits),
    ];

    for (path, label, counter) in unlisted_targets {
        // Authentication runs before route lookup so unlisted /v1 paths return 401 without a
        // credential rather than disclosing route inventory with 404.
        let unauth = http.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "{label} was reached on unauthenticated request (status {})",
            unauth.status()
        );
        assert_eq!(
            unauth.status(),
            StatusCode::UNAUTHORIZED,
            "unauthenticated GET {path} must return 401"
        );

        let mut statuses = Vec::new();
        for (role_label, token) in credentials {
            let resp = http
                .get(format!("{base}{path}"))
                .bearer_auth(token)
                .send()
                .await
                .unwrap();
            statuses.push((role_label, resp.status()));
        }
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "{label} was reached on authenticated requests (statuses: {statuses:?})"
        );
        for (role_label, status) in statuses {
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "authenticated {role_label} GET {path} must be denied with 404"
            );
        }
    }

    // Positive controls on the same extended service: /health stays open and listed /v1 routes work.
    assert_eq!(
        http.get(format!("{base}/health")).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        http.get(format!("{base}/v1/capacity"))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    handle.abort();
}
