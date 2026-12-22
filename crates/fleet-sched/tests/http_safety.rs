//! Exercise the scheduler client's request and error policy through the `fleet` command.

#![expect(clippy::unwrap_used, reason = "a test fails loudly on a broken fixture")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::StatusCode;
use axum::response::Redirect;
use axum::routing::get;
use axum::{Json, Router};
use fleet_sched::api::{ArtifactFile, ArtifactManifest, ErrorBody, FinishedRequest, SubmitRequest};
use fleet_sched::config::ServiceConfig;
use fleet_sched::core::auth::{HttpMethod, Role, Route, RouteBinding};
use fleet_sched::core::{
    ClassName, CleanupOutcome, IdempotencyKey, JobSpec, LoadPerCore, MachineId, Mib, MilliCores, Observation, Pressure,
    Principal, Priority, RetryClass, Submitter, TrustClass, Usage, Volume,
};
use fleet_sched::service::{RegisteredEndpoint, load_credentials, prepare, serve_on};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::process::Command;

const TOKEN: &str = "fixture-token";

fn capacity(server: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fleet"));
    command
        .env_clear()
        .env("FLEET_TOKEN", TOKEN)
        .env("NO_PROXY", "*")
        .args(["--server", server, "capacity", "--json"]);
    command
}

// Test helper serving tiny fake HTTP peer routers (redirects, proxies, bad responses) for CLI client tests.
#[expect(
    clippy::disallowed_methods,
    reason = "integration test helper serves fake peer routers for CLI client safety tests"
)]
async fn serve(router: Router) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "fake redirect peer router in CLI client safety test"
)]
async fn client_rejects_redirects() {
    let reached = Arc::new(AtomicBool::new(false));
    let destination = Router::new().route(
        "/next",
        get({
            let reached = Arc::clone(&reached);
            move || async move {
                reached.store(true, Ordering::Relaxed);
                Json(Vec::<()>::new())
            }
        }),
    );
    let other = serve(destination.clone()).await;
    let mut followed = Vec::new();
    let mut outputs = Vec::new();
    for (target, location) in [
        ("same origin", "/next".to_owned()),
        ("other origin", format!("{other}/next")),
    ] {
        let server = serve(destination.clone().route(
            "/v1/capacity",
            get(move || async move { Redirect::temporary(&location) }),
        ))
        .await;
        outputs.push(capacity(&server).output().await.unwrap());
        if reached.swap(false, Ordering::Relaxed) {
            followed.push(target);
        }
    }
    assert!(followed.is_empty(), "The client followed redirects to {followed:?}.");
    for output in outputs {
        assert!(!output.status.success());
        assert_eq!(
            output.stderr,
            b"The service answered with a redirect (307 Temporary Redirect).\n"
        );
    }
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "fake proxy and peer routers in CLI client safety test"
)]
async fn client_ignores_proxy_environment() {
    let reached = Arc::new(AtomicBool::new(false));
    let proxy = serve(Router::new().fallback({
        let reached = Arc::clone(&reached);
        move || async move {
            reached.store(true, Ordering::Relaxed);
            StatusCode::BAD_GATEWAY
        }
    }))
    .await;
    let server = serve(Router::new().route("/v1/capacity", get(|| async { Json(Vec::<()>::new()) }))).await;
    let output = capacity(&server)
        .env("NO_PROXY", "")
        .env("HTTP_PROXY", proxy)
        .output()
        .await
        .unwrap();
    assert!(
        !reached.load(Ordering::Relaxed),
        "The client contacted the environment proxy."
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"[]\n");
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "fake error-response peer router in CLI client safety test"
)]
async fn client_hides_untyped_error_body() {
    let server = serve(Router::new().route("/v1/capacity", get(|| async { (StatusCode::BAD_GATEWAY, TOKEN) }))).await;
    let output = capacity(&server).output().await.unwrap();
    assert!(!output.status.success());
    assert!(
        output.stderr == b"The service answered 502 Bad Gateway.\n",
        "Expected only the status for an untyped error."
    );
    assert!(output.stdout.is_empty());
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "fake error-response peer router in CLI client safety test"
)]
async fn client_hides_token_in_typed_error() {
    let server = serve(Router::new().route(
        "/v1/capacity",
        get(|| async {
            let body = ErrorBody {
                error: format!("Unexpected value {TOKEN}."),
            };
            (StatusCode::BAD_REQUEST, Json(body))
        }),
    ))
    .await;
    let output = capacity(&server).output().await.unwrap();
    assert!(!output.status.success());
    assert!(
        output.stderr == b"The service answered 400 Bad Request.\n",
        "Expected only the status for an error containing the token."
    );
    assert!(output.stdout.is_empty());
}

struct LiveService {
    dir: tempfile::TempDir,
    base: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for LiveService {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

const DEFAULT_MACHINES: &str = r#"
[[machines]]
id = "mac-build-01"
os = "macos"
arch = "arm64"
trust = "trusted"
cores = 8
load_knee = 2.0
swap_limit_mib = 1024
work_volume = "/"
speed = 1.0
link_mib_per_s = 100

[[machines]]
id = "linux-build-01"
os = "linux"
arch = "x86-64"
trust = "trusted"
cores = 8
load_knee = 2.0
swap_limit_mib = 1024
work_volume = "/"
speed = 1.0
link_mib_per_s = 100
"#;

async fn start_real_service_raw(body_toml: &str, token_files: &[(&str, &str)]) -> LiveService {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in token_files {
        std::fs::write(dir.path().join(name), format!("{content}\n")).unwrap();
    }
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("classes.toml"),
        dir.path().join("classes.toml"),
    )
    .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let toml_path = dir.path().join("service.toml");
    std::fs::write(
        &toml_path,
        format!(
            r#"
listen = "{addr}"
data = "data"
classes = "classes.toml"

{body_toml}
"#
        ),
    )
    .unwrap();
    let config = ServiceConfig::load(&toml_path).unwrap();
    let service = prepare(config).unwrap().protect().unwrap();
    let handle = tokio::spawn(async move {
        let _ = serve_on(listener, service).await;
    });
    LiveService {
        dir,
        base: format!("http://{addr}"),
        handle,
    }
}

async fn start_real_service(extra_toml: &str, token_files: &[(&str, &str)]) -> LiveService {
    start_real_service_raw(&format!("{extra_toml}\n{DEFAULT_MACHINES}"), token_files).await
}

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

const SHORT_LEASE_POLICY: &str = r#"
[policy]
stale_after_ms = 200
lease_ms = 300
requeue_margin_ms = 500
start_within_ms = 5000
aging_interval_ms = 60000
hold_after_ms = 600000
near_best_percent = 20
tick_ms = 50
observe_every_ms = 100
heartbeat_every_ms = 100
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
name = "worker-linux"
role = "worker"
machine = "linux-build-01"
token_file = "worker-linux.token"

[[credentials]]
name = "operator-alice"
role = "operator"
token_file = "operator-alice.token"

[[credentials]]
name = "operator-bob"
role = "operator"
token_file = "operator-bob.token"
"#;

fn healthy_observation() -> Observation {
    Observation {
        load_per_core: LoadPerCore(100),
        busy: MilliCores(1000),
        memory_total: Mib(16_384),
        memory_available: Mib(12_000),
        swap_used: Mib(0),
        pressure: Pressure::Normal,
        disk_free: BTreeMap::from([(Volume::from("/"), Mib(50_000))]),
        fleet_usage: Usage::default(),
        live: BTreeSet::new(),
    }
}

fn sample_job(key: &str, retry: RetryClass) -> SubmitRequest {
    SubmitRequest {
        spec: JobSpec {
            key: IdempotencyKey::from(key),
            class: ClassName::from("batch"),
            trust: TrustClass::Trusted,
            command: vec!["true".to_owned()],
            source: None,
            project: None,
            submitter: Submitter {
                who: Principal::from("ci"),
                machine: MachineId::from("mac-build-01"),
            },
            retry,
            priority: Priority(0),
            demand_override: None,
            artifacts: Vec::new(),
        },
    }
}

/// Independent hand-written expected policy for all 26 `/v1` routes as literal data.
/// Drives the HTTP matrix directly and is checked for exact set equality against `Route::ALL`
/// so a wrong role, binding, method, or path in the production table fails the suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ExpectedRoute {
    method: HttpMethod,
    path: &'static str,
    role: Role,
    binding: RouteBinding,
}

const EXPECTED_ROUTE_POLICY: &[ExpectedRoute] = &[
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/threads",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/threads",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/jobs",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/jobs",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/jobs/{id}",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/jobs/{id}/wait",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/jobs/{id}/cancel",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/jobs/{id}/resolve",
        role: Role::Operator,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/machines/{machine}/quarantines/{attempt}/clear",
        role: Role::Operator,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/jobs/{id}/explain",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/jobs/{id}/logs",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/jobs/{id}/artifacts",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/jobs/{id}/artifacts/{index}",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/capacity",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/classes",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Put,
        path: "/bundles/{commit}",
        role: Role::Client,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/bundles/{commit}",
        role: Role::Worker,
        binding: RouteBinding::None,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/workers/{machine}/settings",
        role: Role::Worker,
        binding: RouteBinding::WorkerMachine,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/workers/{machine}/observe",
        role: Role::Worker,
        binding: RouteBinding::WorkerMachine,
    },
    ExpectedRoute {
        method: HttpMethod::Get,
        path: "/workers/{machine}/orders",
        role: Role::Worker,
        binding: RouteBinding::WorkerMachine,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/attempts/{attempt}/started",
        role: Role::Worker,
        binding: RouteBinding::AttemptMachine,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/attempts/{attempt}/heartbeat",
        role: Role::Worker,
        binding: RouteBinding::AttemptMachine,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/attempts/{attempt}/finished",
        role: Role::Worker,
        binding: RouteBinding::AttemptMachine,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/attempts/{attempt}/log",
        role: Role::Worker,
        binding: RouteBinding::AttemptMachine,
    },
    ExpectedRoute {
        method: HttpMethod::Post,
        path: "/attempts/{attempt}/artifacts",
        role: Role::Worker,
        binding: RouteBinding::AttemptMachine,
    },
    ExpectedRoute {
        method: HttpMethod::Put,
        path: "/attempts/{attempt}/artifacts/{index}",
        role: Role::Worker,
        binding: RouteBinding::AttemptMachine,
    },
];

#[test]
fn production_route_table_matches_expected_policy_fixture() {
    let expected: BTreeSet<ExpectedRoute> = EXPECTED_ROUTE_POLICY.iter().copied().collect();
    assert_eq!(
        expected.len(),
        EXPECTED_ROUTE_POLICY.len(),
        "EXPECTED_ROUTE_POLICY must not contain duplicate entries"
    );
    let actual: BTreeSet<ExpectedRoute> = Route::ALL
        .iter()
        .map(|&route| ExpectedRoute {
            method: route.method(),
            path: route.path(),
            role: route.required_role(),
            binding: route.binding(),
        })
        .collect();
    assert_eq!(actual.len(), Route::ALL.len(), "Route::ALL must not contain duplicates");
    assert_eq!(
        actual, expected,
        "production Route::ALL table must equal hand-written EXPECTED_ROUTE_POLICY"
    );
}

/// Independent hand-written literal allow-list of non-`/v1` public endpoints on the served router.
const EXPECTED_PUBLIC_ENDPOINTS: &[(&str, &str)] = &[("GET", "/health")];

#[tokio::test]
async fn prepared_service_full_inventory_matches_expected_policy_fixture() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("client.token"), "tok-inv-client-001\n").unwrap();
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
token_file = "client.token"
{STANDARD_POLICY}
"#
        ),
    )
    .unwrap();
    let config = ServiceConfig::load(&toml_path).unwrap();
    let prepared = prepare(config).unwrap();

    let expected_v1: BTreeSet<RegisteredEndpoint> = EXPECTED_ROUTE_POLICY
        .iter()
        .map(|entry| RegisteredEndpoint::new(entry.method.to_string(), format!("/v1{}", entry.path)))
        .collect();
    assert_eq!(
        prepared.v1_routes(),
        expected_v1,
        "prepared service /v1 router inventory must equal hand-written EXPECTED_ROUTE_POLICY"
    );

    let mut expected_all = expected_v1;
    for &(method, path) in EXPECTED_PUBLIC_ENDPOINTS {
        assert!(
            expected_all.insert(RegisteredEndpoint::new(method, path)),
            "duplicate public endpoint {method} {path} in fixture"
        );
    }
    assert_eq!(expected_all.len(), 27, "expected 26 /v1 routes plus GET /health");
    assert_eq!(
        prepared.routes(),
        expected_all,
        "prepared service entire router inventory must equal hand-written EXPECTED_ROUTE_POLICY + EXPECTED_PUBLIC_ENDPOINTS"
    );
    prepared.protect().unwrap();
}

/// Verifies the actual compiler diagnostic for calling the `#[cfg(test)]`-only `map_router` hook
/// through the public API: a positive control compiles cleanly, and calling `map_router` fails
/// specifically with `E0599` naming `map_router` on `PreparedService`.
///
/// This supplements the `compile_fail,E0599` doctest on `PreparedService`, because stable rustdoc
/// can accept an unrelated error code under `compile_fail,E0599`.
#[test]
fn prepared_service_does_not_expose_map_router_in_public_api() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("fleet-sched lives under crates/fleet-sched");
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let bin = Path::new(env!("CARGO_BIN_EXE_fleet"));
            bin.parent()
                .and_then(Path::parent)
                .expect("fleet binary lives under <target>/<profile>/fleet")
                .to_path_buf()
        });
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| std::ffi::OsString::from("cargo"));

    let fixture = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(fixture.path().join("src")).unwrap();
    std::fs::copy(workspace_root.join("Cargo.lock"), fixture.path().join("Cargo.lock")).unwrap();
    let manifest_path = fixture.path().join("Cargo.toml");
    let sched_path = manifest_dir.to_str().expect("UTF-8 manifest path");
    std::fs::write(
        &manifest_path,
        format!(
            r#"[package]
name = "fleet-sched-public-api-probe"
version = "0.1.0"
edition = "2024"

[dependencies]
fleet-sched = {{ path = {sched_path:?} }}
"#
        ),
    )
    .unwrap();

    let run_check = |source: &str| {
        std::fs::write(fixture.path().join("src/lib.rs"), source).unwrap();
        std::process::Command::new(&cargo)
            .args(["check", "--offline", "--manifest-path"])
            .arg(&manifest_path)
            .env("CARGO_TARGET_DIR", &target_dir)
            .output()
            .unwrap()
    };

    // Positive control: the public API (`routes` and `protect`) compiles cleanly.
    let ok = run_check(
        r#"
pub fn public_api_ok(service: fleet_sched::service::PreparedService) {
    let _ = service.routes();
    let _ = service.protect();
}
"#,
    );
    assert!(
        ok.status.success(),
        "positive control fixture must compile cleanly:\n{}",
        String::from_utf8_lossy(&ok.stderr)
    );

    // Negative check: calling `map_router` fails with E0599 naming `map_router` on `PreparedService`.
    let bad = run_check(
        r#"
pub fn map_router_absent(service: fleet_sched::service::PreparedService) {
    let _ = service.map_router(|router| router);
}
"#,
    );
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        !bad.status.success(),
        "calling map_router on PreparedService must fail compilation"
    );
    assert!(
        stderr.contains("error[E0599]") && stderr.contains("map_router") && stderr.contains("PreparedService"),
        "expected E0599 mentioning map_router and PreparedService, got:\n{stderr}"
    );
}

fn route_request(client: &reqwest::Client, base: &str, entry: ExpectedRoute, machine: &str) -> reqwest::RequestBuilder {
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let path = entry
        .path
        .replace("{id}", "1")
        .replace("{index}", "0")
        .replace("{commit}", commit)
        .replace("{machine}", machine)
        .replace("{attempt}", "1.1");
    let url = format!("{base}/v1{path}");
    let req = match entry.method {
        HttpMethod::Get => client.get(url),
        HttpMethod::Post => client.post(url),
        HttpMethod::Put => client.put(url),
    };
    match (entry.method, entry.path) {
        (HttpMethod::Post, "/threads") => req.json(&serde_json::json!({"op": "status", "key": "k"})),
        (HttpMethod::Post, "/jobs") => req.json(&sample_job("probe-route-key", RetryClass::Idempotent)),
        (HttpMethod::Post, "/jobs/{id}/resolve") => req.json(&serde_json::json!({"ran": true})),
        (HttpMethod::Post, "/workers/{machine}/observe") => req.json(&healthy_observation()),
        (HttpMethod::Post, "/attempts/{attempt}/finished") => req.json(&FinishedRequest {
            exit: fleet_sched::core::ExitStatus::Code(0),
            cleanup: Some(CleanupOutcome::Clean),
        }),
        (HttpMethod::Post, "/attempts/{attempt}/log") => req.body("line\n"),
        (HttpMethod::Post, "/attempts/{attempt}/artifacts") => req.json(&ArtifactManifest::default()),
        (HttpMethod::Put, "/attempts/{attempt}/artifacts/{index}") => {
            let body = b"artifact-bytes";
            let sha = hex::encode(Sha256::digest(body));
            req.query(&[("sha256", sha)]).body(body.as_slice())
        }
        (HttpMethod::Put, "/bundles/{commit}") => req.body("bundle-bytes"),
        (
            HttpMethod::Get,
            "/workers/{machine}/orders" | "/jobs/{id}/wait" | "/jobs/{id}/logs" | "/jobs/{id}/artifacts",
        ) => req.query(&[("wait_ms", "0")]),
        _ => req,
    }
}

#[tokio::test]
async fn every_v1_route_enforces_its_required_role_on_real_router() {
    let client_tok = "tok-client-throwaway-001";
    let worker_mac_tok = "tok-worker-mac-throwaway-002";
    let worker_linux_tok = "tok-worker-linux-throwaway-003";
    let op_alice_tok = "tok-op-alice-throwaway-004";
    let op_bob_tok = "tok-op-bob-throwaway-005";
    let svc = start_real_service(
        &format!("{STANDARD_POLICY}\n{ROLE_CREDENTIALS}"),
        &[
            ("client.token", client_tok),
            ("worker-mac.token", worker_mac_tok),
            ("worker-linux.token", worker_linux_tok),
            ("operator-alice.token", op_alice_tok),
            ("operator-bob.token", op_bob_tok),
        ],
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // /health stays open without credentials.
    let health = http.get(format!("{}/health", svc.base)).send().await.unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    // Seed a bundle so GET /v1/bundles/{commit} returns 200 for the worker positive control.
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let put_res = http
        .put(format!("{}/v1/bundles/{commit}", svc.base))
        .bearer_auth(client_tok)
        .body("seed-bundle")
        .send()
        .await
        .unwrap();
    assert_eq!(put_res.status(), StatusCode::NO_CONTENT);

    // Check every route from the hand-written EXPECTED_ROUTE_POLICY fixture against missing,
    // empty, unknown, wrong roles, and the expected role.
    let role_tokens = [
        (Role::Client, client_tok),
        (Role::Worker, worker_mac_tok),
        (Role::Operator, op_alice_tok),
    ];
    for &entry in EXPECTED_ROUTE_POLICY {
        let label = format!("{} {}", entry.method, entry.path);
        // Missing token -> 401
        let no_auth = route_request(&http, &svc.base, entry, "mac-build-01")
            .send()
            .await
            .unwrap();
        assert_eq!(
            no_auth.status(),
            StatusCode::UNAUTHORIZED,
            "{label} must reject missing token with 401"
        );

        // Empty bearer token -> 401
        let empty_auth = route_request(&http, &svc.base, entry, "mac-build-01")
            .header("Authorization", "Bearer ")
            .send()
            .await
            .unwrap();
        assert_eq!(
            empty_auth.status(),
            StatusCode::UNAUTHORIZED,
            "{label} must reject empty bearer with 401"
        );

        // Unknown token -> 401
        let unknown_auth = route_request(&http, &svc.base, entry, "mac-build-01")
            .bearer_auth("tok-totally-unknown-999")
            .send()
            .await
            .unwrap();
        assert_eq!(
            unknown_auth.status(),
            StatusCode::UNAUTHORIZED,
            "{label} must reject unknown token with 401"
        );

        for (role, tok) in role_tokens {
            let resp = route_request(&http, &svc.base, entry, "mac-build-01")
                .bearer_auth(tok)
                .send()
                .await
                .unwrap();
            if role == entry.role {
                assert!(
                    !matches!(
                        resp.status(),
                        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
                    ),
                    "positive control failed for {label} with {role}: got {}",
                    resp.status()
                );
            } else {
                assert_eq!(
                    resp.status(),
                    StatusCode::FORBIDDEN,
                    "negative control failed for {label}: {role} must get 403, got {}",
                    resp.status()
                );
            }
        }
    }

    // Explicitly verify shared-path method split on /v1/bundles/{commit}:
    // PUT requires client (worker gets 403), GET requires worker (client gets 403).
    assert_eq!(
        http.put(format!("{}/v1/bundles/{commit}", svc.base))
            .bearer_auth(worker_mac_tok)
            .body("bad")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.get(format!("{}/v1/bundles/{commit}", svc.base))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.get(format!("{}/v1/bundles/{commit}", svc.base))
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn worker_credential_is_bound_to_one_machine_for_worker_and_attempt_routes() {
    let client_tok = "tok-client-a2-001";
    let worker_mac_tok = "tok-worker-mac-a2-002";
    let worker_linux_tok = "tok-worker-linux-a2-003";
    let op_alice_tok = "tok-op-alice-a2-004";
    let op_bob_tok = "tok-op-bob-a2-005";
    let svc = start_real_service(
        &format!("{STANDARD_POLICY}\n{ROLE_CREDENTIALS}"),
        &[
            ("client.token", client_tok),
            ("worker-mac.token", worker_mac_tok),
            ("worker-linux.token", worker_linux_tok),
            ("operator-alice.token", op_alice_tok),
            ("operator-bob.token", op_bob_tok),
        ],
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Worker routes (from hand-written fixture): own machine accepted, other machine refused (403).
    for &entry in EXPECTED_ROUTE_POLICY
        .iter()
        .filter(|entry| entry.binding == RouteBinding::WorkerMachine)
    {
        let label = format!("{} {}", entry.method, entry.path);
        let own = route_request(&http, &svc.base, entry, "mac-build-01")
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap();
        assert!(own.status().is_success(), "{label} own machine: {}", own.status());

        let other = route_request(&http, &svc.base, entry, "linux-build-01")
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            other.status(),
            StatusCode::FORBIDDEN,
            "{label} other machine must be 403"
        );
    }

    // 2. Submit a job: only mac-build-01 has observed, so attempt 1.1 is assigned to mac-build-01.
    let submitted = http
        .post(format!("{}/v1/jobs", svc.base))
        .bearer_auth(client_tok)
        .json(&sample_job("a2-bound-job", RetryClass::Idempotent))
        .send()
        .await
        .unwrap();
    assert_eq!(submitted.status(), StatusCode::OK);
    let orders: serde_json::Value = http
        .get(format!("{}/v1/workers/mac-build-01/orders?wait_ms=0", svc.base))
        .bearer_auth(worker_mac_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        orders["assign"][0]["attempt"], "1.1",
        "expected 1.1 on mac-build-01: {orders}"
    );

    // 3. Every attempt route (from hand-written fixture) for 1.1 must reject worker-linux (403).
    for &entry in EXPECTED_ROUTE_POLICY
        .iter()
        .filter(|entry| entry.binding == RouteBinding::AttemptMachine)
    {
        let label = format!("{} {}", entry.method, entry.path);
        let wrong_worker = route_request(&http, &svc.base, entry, "linux-build-01")
            .bearer_auth(worker_linux_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            wrong_worker.status(),
            StatusCode::FORBIDDEN,
            "worker-linux must be refused on mac-build-01's attempt for {label}"
        );
    }

    // Positive controls on the owning worker (mac-build-01).
    let artifact_bytes = b"hello-artifact";
    let artifact_sha = hex::encode(Sha256::digest(artifact_bytes));
    assert_eq!(
        http.post(format!("{}/v1/attempts/1.1/started", svc.base))
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.post(format!("{}/v1/attempts/1.1/heartbeat", svc.base))
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.post(format!("{}/v1/attempts/1.1/log", svc.base))
            .bearer_auth(worker_mac_tok)
            .body("output line\n")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        http.put(format!(
            "{}/v1/attempts/1.1/artifacts/0?sha256={artifact_sha}",
            svc.base
        ))
        .bearer_auth(worker_mac_tok)
        .body(artifact_bytes.as_slice())
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        http.post(format!("{}/v1/attempts/1.1/artifacts", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&ArtifactManifest {
                files: vec![ArtifactFile {
                    path: "out.txt".to_owned(),
                    size: artifact_bytes.len() as u64,
                    sha256: artifact_sha,
                    executable: false,
                }],
                missing: Vec::new(),
            })
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        http.post(format!("{}/v1/attempts/1.1/finished", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&FinishedRequest {
                exit: fleet_sched::core::ExitStatus::Code(0),
                cleanup: Some(CleanupOutcome::Clean),
            })
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn resolve_records_operator_credential_name_and_ignores_body_who() {
    let client_tok = "tok-client-a3-001";
    let worker_mac_tok = "tok-worker-mac-a3-002";
    let worker_linux_tok = "tok-worker-linux-a3-003";
    let op_alice_tok = "tok-op-alice-a3-004";
    let op_bob_tok = "tok-op-bob-a3-005";
    let svc = start_real_service(
        &format!("{SHORT_LEASE_POLICY}\n{ROLE_CREDENTIALS}"),
        &[
            ("client.token", client_tok),
            ("worker-mac.token", worker_mac_tok),
            ("worker-linux.token", worker_linux_tok),
            ("operator-alice.token", op_alice_tok),
            ("operator-bob.token", op_bob_tok),
        ],
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Observe on mac-build-01, submit two AtMostOnce jobs, start both, and let their leases lapse.
    assert_eq!(
        http.post(format!("{}/v1/workers/mac-build-01/observe", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&healthy_observation())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    for key in ["amo-1", "amo-2"] {
        assert_eq!(
            http.post(format!("{}/v1/jobs", svc.base))
                .bearer_auth(client_tok)
                .json(&sample_job(key, RetryClass::AtMostOnce))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    for attempt in ["1.1", "2.1"] {
        assert_eq!(
            http.post(format!("{}/v1/attempts/{attempt}/started", svc.base))
                .bearer_auth(worker_mac_tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    // Wait for lease_ms (300ms) + tick_ms (50ms) to move both jobs into NeedsConfirmation.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let j1: serde_json::Value = http
            .get(format!("{}/v1/jobs/1", svc.base))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let j2: serde_json::Value = http
            .get(format!("{}/v1/jobs/2", svc.base))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if j1["state"].get("needs-confirmation").is_some() && j2["state"].get("needs-confirmation").is_some() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "jobs did not enter needs-confirmation: {j1} / {j2}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // Client and worker cannot resolve.
    for tok in [client_tok, worker_mac_tok] {
        assert_eq!(
            http.post(format!("{}/v1/jobs/1/resolve", svc.base))
                .bearer_auth(tok)
                .json(&serde_json::json!({ "ran": true, "who": "spoofed" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    // Operator Alice sends a spoofed `who` in the body; audit must record `operator-alice`.
    let res1 = http
        .post(format!("{}/v1/jobs/1/resolve", svc.base))
        .bearer_auth(op_alice_tok)
        .json(&serde_json::json!({ "ran": true, "who": "spoofed-attacker" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res1.status(), StatusCode::OK);

    // Operator Bob omits `who` entirely; audit must record `operator-bob`.
    let res2 = http
        .post(format!("{}/v1/jobs/2/resolve", svc.base))
        .bearer_auth(op_bob_tok)
        .json(&serde_json::json!({ "ran": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(res2.status(), StatusCode::OK);

    let audit = std::fs::read_to_string(svc.dir.path().join("data/resolutions.jsonl")).unwrap();
    let lines: Vec<serde_json::Value> = audit.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(lines.len(), 2, "{audit}");
    assert_eq!(
        lines[0],
        serde_json::json!({ "job": 1, "ran": true, "who": "operator-alice" })
    );
    assert_eq!(
        lines[1],
        serde_json::json!({ "job": 2, "ran": false, "who": "operator-bob" })
    );
}

#[tokio::test]
async fn legacy_token_file_is_client_only() {
    let token = "legacy-only-throwaway-token";
    let thread_broker_toml = format!(
        r#"
token_file = "token"
{STANDARD_POLICY}

[threads]
cores_per_thread = 1
mb_per_thread = 1000

[threads.hosts.rack]
limit = 2

[threads.hosts.rack.environments.east]
limit = 2
protect_cores = 0
protect_mb = 0
projects = ["example/repo"]
"#
    );
    // Matches live production: only legacy `token_file`, thread routing enabled, zero machines.
    let svc = start_real_service_raw(&thread_broker_toml, &[("token", token)]).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. GET /v1/threads returns 200 with an empty board before any reservation.
    let empty_resp = http
        .get(format!("{}/v1/threads", svc.base))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(empty_resp.status(), StatusCode::OK);
    let empty_board: serde_json::Value = empty_resp.json().await.unwrap();
    assert_eq!(empty_board["requests"], serde_json::json!([]));
    assert_eq!(empty_board["holds"], serde_json::json!({}));
    assert_eq!(empty_board["totals"]["requests"], 0);

    // 2. POST /v1/threads reserve returns 200 with a launch grant.
    let now_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let reserve_resp = http
        .post(format!("{}/v1/threads", svc.base))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "op": "reserve",
            "key": "legacy-thread-1",
            "project": "example/repo",
            "model": "codex/example",
            "samples": {
                "east": {
                    "at_ms": now_ms,
                    "active": 0,
                    "cpu_count": 8,
                    "cpu_used_percent": 10,
                    "available_mb": 8000,
                    "healthy": true,
                    "projects": { "example/repo": "proj-1" },
                    "models": ["codex/example"]
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reserve_resp.status(), StatusCode::OK);
    let reserve_body: serde_json::Value = reserve_resp.json().await.unwrap();
    assert_eq!(reserve_body["key"], "legacy-thread-1");
    assert_eq!(reserve_body["state"], "launch");
    assert_eq!(reserve_body["target"]["environmentId"], "east");
    assert_eq!(reserve_body["target"]["projectId"], "proj-1");
    assert_eq!(reserve_body["target"]["providerInstanceId"], "codex");
    assert_eq!(reserve_body["target"]["model"], "example");

    // 3. POST /v1/threads status returns 200 showing the reservation is held on east.
    let status_resp = http
        .post(format!("{}/v1/threads", svc.base))
        .bearer_auth(token)
        .json(&serde_json::json!({ "op": "status", "key": "legacy-thread-1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let status_body: serde_json::Value = status_resp.json().await.unwrap();
    assert_eq!(status_body["key"], "legacy-thread-1");
    assert_eq!(status_body["state"], "held");
    assert_eq!(status_body["environment"], "east");
    assert_eq!(status_body["evidence"]["decision"]["target"]["environmentId"], "east");

    // 4. GET /v1/threads returns 200 with the one matching held key.
    let held_resp = http
        .get(format!("{}/v1/threads", svc.base))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(held_resp.status(), StatusCode::OK);
    let held_board: serde_json::Value = held_resp.json().await.unwrap();
    let requests = held_board["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 1, "{held_board}");
    assert_eq!(requests[0]["key"], "legacy-thread-1");
    assert_eq!(requests[0]["state"], "held");
    assert_eq!(requests[0]["environment"], "east");
    assert_eq!(held_board["holds"], serde_json::json!({ "legacy-thread-1": "east" }));
    assert_eq!(held_board["totals"]["requests"], 1);

    // Every client route passes auth; every worker and operator route is refused with 403.
    for &entry in EXPECTED_ROUTE_POLICY {
        let label = format!("{} {}", entry.method, entry.path);
        let resp = route_request(&http, &svc.base, entry, "mac-build-01")
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        if entry.role == Role::Client {
            assert!(
                !matches!(
                    resp.status(),
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
                ),
                "legacy token must keep serving client route {label}, got {}",
                resp.status()
            );
        } else {
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "legacy token must be refused on non-client route {label}, got {}",
                resp.status()
            );
        }
    }

    // A real `fleet worker` cannot start on the legacy shared token: it exits non-zero promptly.
    let worker_out = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Command::new(env!("CARGO_BIN_EXE_fleet"))
            .env_clear()
            .env("NO_PROXY", "*")
            .args([
                "worker",
                "--machine",
                "mac-build-01",
                "--server",
                &svc.base,
                "--token-file",
            ])
            .arg(svc.dir.path().join("token"))
            .arg("--data")
            .arg(svc.dir.path().join("worker-data"))
            .output(),
    )
    .await
    .expect("fleet worker must fail fast on 403, not loop")
    .unwrap();
    assert!(
        !worker_out.status.success(),
        "fleet worker must not start on the legacy client token"
    );
    let stderr = String::from_utf8_lossy(&worker_out.stderr);
    assert!(stderr.contains("403"), "expected 403 error from worker, got: {stderr}");
}

#[test]
fn duplicate_tokens_across_credentials_are_refused_without_leaking_secret() {
    let dir = tempfile::tempdir().unwrap();
    let shared_secret = "shared-secret-must-never-appear-in-error";
    std::fs::write(dir.path().join("a.token"), format!("{shared_secret}\n")).unwrap();
    std::fs::write(dir.path().join("b.token"), format!("{shared_secret}\n")).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("classes.toml"),
        dir.path().join("classes.toml"),
    )
    .unwrap();
    let cfg_path = dir.path().join("service.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
listen = "127.0.0.1:7480"
data = "data"
classes = "classes.toml"
{STANDARD_POLICY}

[[credentials]]
name = "client-one"
role = "client"
token_file = "a.token"

[[credentials]]
name = "operator-one"
role = "operator"
token_file = "b.token"
"#
        ),
    )
    .unwrap();
    let cfg = ServiceConfig::load(&cfg_path).unwrap();
    let err = load_credentials(&cfg.credentials).unwrap_err().to_string();
    assert!(err.contains("client-one") && err.contains("operator-one"), "{err}");
    assert!(!err.contains(shared_secret), "error leaked token: {err}");
}

// Black-box HTTP probes for unknown paths, wrong methods, and trailing-slash variants on the
// live `/v1` router, plus unauthenticated 401 checks so route existence is never disclosed before
// authentication.

#[tokio::test]
async fn unlisted_v1_method_path_pairs_never_reach_a_handler() {
    let client_tok = "tok-client-unlisted-001";
    let worker_mac_tok = "tok-worker-mac-unlisted-002";
    let worker_linux_tok = "tok-worker-linux-unlisted-003";
    let op_alice_tok = "tok-op-alice-unlisted-004";
    let op_bob_tok = "tok-op-bob-unlisted-005";
    let svc = start_real_service(
        &format!("{STANDARD_POLICY}\n{ROLE_CREDENTIALS}"),
        &[
            ("client.token", client_tok),
            ("worker-mac.token", worker_mac_tok),
            ("worker-linux.token", worker_linux_tok),
            ("operator-alice.token", op_alice_tok),
            ("operator-bob.token", op_bob_tok),
        ],
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let commit = "0123456789abcdef0123456789abcdef01234567";

    let probes: Vec<(reqwest::Method, String, StatusCode)> = vec![
        // Unknown paths under /v1 -> 404.
        (reqwest::Method::GET, "/v1/unknown".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::POST, "/v1/unknown".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::GET, "/v1/health".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::GET, "/v1/admin".to_owned(), StatusCode::NOT_FOUND),
        // Paths under /v1 that would only exist if someone mounted an unlisted endpoint -> 404.
        (reqwest::Method::GET, "/v1/x".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::GET, "/v1/extra".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::GET, "/v1/debug".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::GET, "/v1/metrics".to_owned(), StatusCode::NOT_FOUND),
        // Known paths with unlisted HTTP methods -> 405.
        (
            reqwest::Method::DELETE,
            "/v1/jobs".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::PUT,
            "/v1/jobs".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::PATCH,
            "/v1/jobs".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::POST,
            "/v1/capacity".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::PUT,
            "/v1/capacity".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::POST,
            "/v1/classes".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::DELETE,
            "/v1/threads".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::PUT,
            "/v1/threads".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::POST,
            format!("/v1/bundles/{commit}"),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::DELETE,
            format!("/v1/bundles/{commit}"),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::GET,
            "/v1/jobs/1/cancel".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::GET,
            "/v1/jobs/1/resolve".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::DELETE,
            "/v1/jobs/1".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::POST,
            "/v1/workers/mac-build-01/settings".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::GET,
            "/v1/workers/mac-build-01/observe".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            reqwest::Method::GET,
            "/v1/attempts/1.1/started".to_owned(),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        // Trailing-slash variants of known paths -> 404.
        (reqwest::Method::GET, "/v1/jobs/".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::POST, "/v1/jobs/".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::GET, "/v1/capacity/".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::GET, "/v1/classes/".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::GET, "/v1/threads/".to_owned(), StatusCode::NOT_FOUND),
        (reqwest::Method::POST, "/v1/threads/".to_owned(), StatusCode::NOT_FOUND),
    ];

    for (method, path, expected_status) in probes {
        // Unauthenticated requests to unlisted /v1 paths must get 401 (never 404/405) so the
        // route inventory is not disclosed before authentication.
        let unauth = http
            .request(method.clone(), format!("{}{path}", svc.base))
            .send()
            .await
            .unwrap();
        assert_eq!(
            unauth.status(),
            StatusCode::UNAUTHORIZED,
            "unauthenticated {method} {path} must return 401, got {}",
            unauth.status()
        );

        let resp = http
            .request(method.clone(), format!("{}{path}", svc.base))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            expected_status,
            "unlisted endpoint {method} {path} must return {expected_status}, got {}",
            resp.status()
        );
    }
}

/// Method contract for `HEAD` and `OPTIONS` on `/v1`: unauthenticated requests get `401`,
/// authenticated requests on known paths get `405` (no implicit `HEAD` on `GET` routes and no
/// CORS preflight), and authenticated requests on unknown `/v1` paths get `404`.
#[tokio::test]
async fn head_and_options_method_contract_on_v1_routes() {
    let client_tok = "tok-client-method-001";
    let worker_mac_tok = "tok-worker-mac-method-002";
    let worker_linux_tok = "tok-worker-linux-method-003";
    let op_alice_tok = "tok-op-alice-method-004";
    let op_bob_tok = "tok-op-bob-method-005";
    let svc = start_real_service(
        &format!("{STANDARD_POLICY}\n{ROLE_CREDENTIALS}"),
        &[
            ("client.token", client_tok),
            ("worker-mac.token", worker_mac_tok),
            ("worker-linux.token", worker_linux_tok),
            ("operator-alice.token", op_alice_tok),
            ("operator-bob.token", op_bob_tok),
        ],
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let concrete_path = |pattern: &str| {
        format!(
            "/v1{}",
            pattern
                .replace("{id}", "1")
                .replace("{index}", "0")
                .replace("{commit}", commit)
                .replace("{machine}", "mac-build-01")
                .replace("{attempt}", "1.1")
        )
    };

    // Every GET route in the hand-written fixture must reject HEAD: 401 unauthenticated, 405 with
    // the route's own valid credential.
    let get_routes: Vec<ExpectedRoute> = EXPECTED_ROUTE_POLICY
        .iter()
        .copied()
        .filter(|entry| entry.method == HttpMethod::Get)
        .collect();
    assert_eq!(get_routes.len(), 13, "expected 13 GET routes in fixture");

    for entry in get_routes {
        let path = concrete_path(entry.path);
        let tok = match entry.role {
            Role::Client => client_tok,
            Role::Worker => worker_mac_tok,
            Role::Operator => op_alice_tok,
        };

        let unauth_head = http.head(format!("{}{path}", svc.base)).send().await.unwrap();
        assert_eq!(
            unauth_head.status(),
            StatusCode::UNAUTHORIZED,
            "unauthenticated HEAD {path} must return 401"
        );

        let auth_head = http
            .head(format!("{}{path}", svc.base))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            auth_head.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "authenticated HEAD {path} with {} credential must return 405",
            entry.role
        );
    }

    // OPTIONS on every distinct known /v1 path: 401 unauthenticated, 405 authenticated.
    let known_paths: BTreeSet<&str> = EXPECTED_ROUTE_POLICY.iter().map(|entry| entry.path).collect();
    assert!(!known_paths.is_empty());
    for pattern in known_paths {
        let path = concrete_path(pattern);

        let unauth_opt = http
            .request(reqwest::Method::OPTIONS, format!("{}{path}", svc.base))
            .send()
            .await
            .unwrap();
        assert_eq!(
            unauth_opt.status(),
            StatusCode::UNAUTHORIZED,
            "unauthenticated OPTIONS {path} must return 401"
        );

        let auth_opt = http
            .request(reqwest::Method::OPTIONS, format!("{}{path}", svc.base))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            auth_opt.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "authenticated OPTIONS {path} must return 405"
        );
    }

    // Unknown /v1 path: 401 unauthenticated, 404 authenticated for both HEAD and OPTIONS.
    for method in [reqwest::Method::HEAD, reqwest::Method::OPTIONS] {
        let unauth = http
            .request(method.clone(), format!("{}/v1/unknown", svc.base))
            .send()
            .await
            .unwrap();
        assert_eq!(
            unauth.status(),
            StatusCode::UNAUTHORIZED,
            "unauthenticated {method} /v1/unknown must return 401"
        );
        let auth = http
            .request(method.clone(), format!("{}/v1/unknown", svc.base))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            auth.status(),
            StatusCode::NOT_FOUND,
            "authenticated {method} /v1/unknown must return 404"
        );
    }

    // Positive controls: GET on known routes with matching credentials still returns 200.
    assert_eq!(
        http.get(format!("{}/v1/capacity", svc.base))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.get(format!("{}/v1/workers/mac-build-01/settings", svc.base))
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

/// Every 401 and 403 body is generic and identical in shape regardless of credential or refusal
/// reason, and never includes configured credential names or secret tokens.
#[tokio::test]
async fn auth_error_bodies_are_generic_and_hide_credential_names() {
    let client_tok = "tok-client-err-001";
    let worker_mac_tok = "tok-worker-mac-err-002";
    let worker_linux_tok = "tok-worker-linux-err-003";
    let op_alice_tok = "tok-op-alice-err-004";
    let op_bob_tok = "tok-op-bob-err-005";
    let svc = start_real_service(
        &format!("{STANDARD_POLICY}\n{ROLE_CREDENTIALS}"),
        &[
            ("client.token", client_tok),
            ("worker-mac.token", worker_mac_tok),
            ("worker-linux.token", worker_linux_tok),
            ("operator-alice.token", op_alice_tok),
            ("operator-bob.token", op_bob_tok),
        ],
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Seed an attempt on mac-build-01 so we can trigger a wrong-machine 403 on an attempt route.
    assert_eq!(
        http.post(format!("{}/v1/workers/mac-build-01/observe", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&healthy_observation())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        http.post(format!("{}/v1/jobs", svc.base))
            .bearer_auth(client_tok)
            .json(&sample_job("generic-403-job", RetryClass::Idempotent))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    let forbidden_strings = [
        "client-ci",
        "worker-mac",
        "worker-linux",
        "operator-alice",
        "operator-bob",
        "mac-build-01",
        "linux-build-01",
        client_tok,
        worker_mac_tok,
        worker_linux_tok,
        op_alice_tok,
        op_bob_tok,
    ];

    let unauth_responses = [
        http.get(format!("{}/v1/capacity", svc.base)).send().await.unwrap(),
        http.get(format!("{}/v1/capacity", svc.base))
            .header("Authorization", "Bearer ")
            .send()
            .await
            .unwrap(),
        http.get(format!("{}/v1/capacity", svc.base))
            .header("Authorization", "Basic dXNlcjpwYXNz")
            .send()
            .await
            .unwrap(),
        http.get(format!("{}/v1/capacity", svc.base))
            .bearer_auth("tok-unknown-999")
            .send()
            .await
            .unwrap(),
        http.get(format!("{}/v1/unlisted", svc.base)).send().await.unwrap(),
    ];
    let mut unauth_bodies = Vec::new();
    for resp in unauth_responses {
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let text = resp.text().await.unwrap();
        let parsed: ErrorBody = serde_json::from_str(&text).unwrap();
        assert!(!parsed.error.is_empty());
        for forbidden in forbidden_strings {
            assert!(!text.contains(forbidden), "401 body leaked {forbidden:?}: {text}");
        }
        unauth_bodies.push(text);
    }
    for pair in unauth_bodies.windows(2) {
        assert_eq!(pair[0], pair[1], "401 bodies must be identical");
    }

    let forbidden_responses = [
        // Wrong role across all three roles.
        http.get(format!("{}/v1/workers/mac-build-01/settings", svc.base))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap(),
        http.post(format!("{}/v1/jobs/1/resolve", svc.base))
            .bearer_auth(client_tok)
            .json(&serde_json::json!({ "ran": true }))
            .send()
            .await
            .unwrap(),
        http.get(format!("{}/v1/capacity", svc.base))
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap(),
        http.post(format!("{}/v1/jobs/1/resolve", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&serde_json::json!({ "ran": true }))
            .send()
            .await
            .unwrap(),
        http.get(format!("{}/v1/capacity", svc.base))
            .bearer_auth(op_alice_tok)
            .send()
            .await
            .unwrap(),
        http.get(format!("{}/v1/workers/mac-build-01/settings", svc.base))
            .bearer_auth(op_alice_tok)
            .send()
            .await
            .unwrap(),
        // Wrong machine on worker routes and attempt routes.
        http.get(format!("{}/v1/workers/linux-build-01/settings", svc.base))
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap(),
        http.post(format!("{}/v1/workers/linux-build-01/observe", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&healthy_observation())
            .send()
            .await
            .unwrap(),
        http.post(format!("{}/v1/attempts/1.1/started", svc.base))
            .bearer_auth(worker_linux_tok)
            .send()
            .await
            .unwrap(),
    ];
    let mut forbidden_bodies = Vec::new();
    for resp in forbidden_responses {
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let text = resp.text().await.unwrap();
        let parsed: ErrorBody = serde_json::from_str(&text).unwrap();
        assert!(!parsed.error.is_empty());
        for forbidden in forbidden_strings {
            assert!(!text.contains(forbidden), "403 body leaked {forbidden:?}: {text}");
        }
        forbidden_bodies.push(text);
    }
    for pair in forbidden_bodies.windows(2) {
        assert_eq!(
            pair[0], pair[1],
            "403 bodies for wrong role and wrong machine must be identical"
        );
    }
}

/// Sends a raw HTTP/1.1 GET request over TCP with verbatim header lines so no HTTP client library
/// can normalise duplicate headers, double spaces, or trailing whitespace.
async fn send_raw_http_get(addr: &str, path: &str, raw_headers: &[&str]) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for line in raw_headers {
        request.push_str(line);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8(response).unwrap();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("malformed HTTP response: {text:?}"));
    let status_line = head.lines().next().unwrap();
    let status: u16 = status_line.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, body.to_owned())
}

/// Localhost raw-HTTP defensive contract for `Authorization` headers on `/v1`:
/// - `Bearer` scheme is matched case-insensitively (RFC 9110).
/// - Trailing horizontal whitespace (` ` / `\t`) is trimmed by the HTTP/1.1 layer and accepted.
/// - Missing header, omitted/wrong scheme, double space after scheme, empty token, prefix,
///   extension, 70 KB token, and duplicate `Authorization` headers (in any order) all return
///   `401` with the exact generic error body.
#[tokio::test]
async fn credential_header_defensive_contract_on_localhost() {
    let client_tok = "tok-client-hdr-001";
    let worker_mac_tok = "tok-worker-mac-hdr-002";
    let worker_linux_tok = "tok-worker-linux-hdr-003";
    let op_alice_tok = "tok-op-alice-hdr-004";
    let op_bob_tok = "tok-op-bob-hdr-005";
    let svc = start_real_service(
        &format!("{STANDARD_POLICY}\n{ROLE_CREDENTIALS}"),
        &[
            ("client.token", client_tok),
            ("worker-mac.token", worker_mac_tok),
            ("worker-linux.token", worker_linux_tok),
            ("operator-alice.token", op_alice_tok),
            ("operator-bob.token", op_bob_tok),
        ],
    )
    .await;
    let addr = svc.base.strip_prefix("http://").unwrap();
    let generic_401_body = r#"{"error":"The request has no valid bearer token. Check the token file."}"#;

    // Positive controls: accepted scheme spellings and HTTP-layer-trimmed trailing whitespace.
    let accepted_cases: [(&str, &[&str]); 6] = [
        ("Bearer title case", &["Authorization: Bearer tok-client-hdr-001"]),
        ("bearer lowercase", &["Authorization: bearer tok-client-hdr-001"]),
        ("BEARER uppercase", &["Authorization: BEARER tok-client-hdr-001"]),
        ("BeArEr mixed case", &["Authorization: BeArEr tok-client-hdr-001"]),
        ("trailing space", &["Authorization: Bearer tok-client-hdr-001 "]),
        ("trailing tab", &["Authorization: Bearer tok-client-hdr-001\t"]),
    ];
    for (label, headers) in accepted_cases {
        let (status, body) = send_raw_http_get(addr, "/v1/capacity", headers).await;
        assert_eq!(
            status, 200,
            "accepted case '{label}' returned {status} with body {body:?}"
        );
        assert!(
            body.starts_with('['),
            "accepted case '{label}' returned unexpected body {body:?}"
        );
    }

    // Negative cases: every invalid or ambiguous Authorization header returns 401 + generic body.
    let huge_header = format!("Authorization: Bearer {}", "a".repeat(70 * 1024));
    let rejected_cases: Vec<(&str, Vec<&str>)> = vec![
        ("no header", vec![]),
        ("scheme omitted", vec!["Authorization: tok-client-hdr-001"]),
        ("wrong scheme Basic", vec!["Authorization: Basic dXNlcjpwYXNz"]),
        ("wrong scheme Token", vec!["Authorization: Token tok-client-hdr-001"]),
        (
            "two spaces after scheme",
            vec!["Authorization: Bearer  tok-client-hdr-001"],
        ),
        ("empty token with space", vec!["Authorization: Bearer "]),
        ("empty token without space", vec!["Authorization: Bearer"]),
        ("prefix of valid token", vec!["Authorization: Bearer tok-client-hdr-00"]),
        (
            "extension of valid token",
            vec!["Authorization: Bearer tok-client-hdr-001x"],
        ),
        ("70 KB token", vec![huge_header.as_str()]),
        (
            "duplicate headers good-then-bad",
            vec![
                "Authorization: Bearer tok-client-hdr-001",
                "Authorization: Bearer tok-wrong-999",
            ],
        ),
        (
            "duplicate headers bad-then-good",
            vec![
                "Authorization: Bearer tok-wrong-999",
                "Authorization: Bearer tok-client-hdr-001",
            ],
        ),
        (
            "duplicate headers good-then-good",
            vec![
                "Authorization: Bearer tok-client-hdr-001",
                "Authorization: Bearer tok-client-hdr-001",
            ],
        ),
    ];
    for (label, headers) in rejected_cases {
        let (status, body) = send_raw_http_get(addr, "/v1/capacity", &headers).await;
        assert_eq!(
            status, 401,
            "rejected case '{label}' must return 401, got {status} with body {body:?}"
        );
        assert_eq!(
            body, generic_401_body,
            "rejected case '{label}' must return exact generic 401 body"
        );
    }
}

#[tokio::test]
async fn submit_without_trust_is_rejected_with_clear_error() {
    let client_tok = "tok-client-b1-001";
    let svc = start_real_service(
        &format!("token_file = \"token\"\n{STANDARD_POLICY}"),
        &[("token", client_tok)],
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let missing_trust = serde_json::json!({
        "spec": {
            "key": "no-trust-key",
            "class": "batch",
            "command": ["true"],
            "source": null,
            "project": null,
            "submitter": { "who": "ci", "machine": "mac-build-01" },
            "retry": "idempotent",
            "priority": 0,
            "demand_override": null,
            "artifacts": []
        }
    });
    let resp = http
        .post(format!("{}/v1/jobs", svc.base))
        .bearer_auth(client_tok)
        .json(&missing_trust)
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_client_error(),
        "job without trust must be rejected with 4xx, got {}",
        resp.status()
    );
    let body = resp.text().await.unwrap();
    assert!(body.contains("trust"), "error must mention missing trust: {body}");
}

#[tokio::test]
async fn finished_without_cleanup_fails_closed_except_never_ran() {
    let client_tok = "tok-client-fc-001";
    let worker_mac_tok = "tok-worker-mac-fc-002";
    let worker_linux_tok = "tok-worker-linux-fc-003";
    let op_alice_tok = "tok-op-alice-fc-004";
    let op_bob_tok = "tok-op-bob-fc-005";
    let svc = start_real_service(
        &format!("{STANDARD_POLICY}\n{ROLE_CREDENTIALS}"),
        &[
            ("client.token", client_tok),
            ("worker-mac.token", worker_mac_tok),
            ("worker-linux.token", worker_linux_tok),
            ("operator-alice.token", op_alice_tok),
            ("operator-bob.token", op_bob_tok),
        ],
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Observe only on mac-build-01 so assignments go there.
    assert_eq!(
        http.post(format!("{}/v1/workers/mac-build-01/observe", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&healthy_observation())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );

    // 1. Attempt 1.1 never started, old worker omits `cleanup`: stays clean, reservation released.
    assert_eq!(
        http.post(format!("{}/v1/jobs", svc.base))
            .bearer_auth(client_tok)
            .json(&sample_job("fc-never-ran", RetryClass::Idempotent))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.post(format!("{}/v1/attempts/1.1/finished", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&serde_json::json!({ "exit": "not-started" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    // Job 1 was requeued and re-assigned as 1.2 because mac-build-01 was NOT quarantined.
    let cap_before: Vec<serde_json::Value> = http
        .get(format!("{}/v1/capacity", svc.base))
        .bearer_auth(client_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mac = cap_before.iter().find(|m| m["machine"] == "mac-build-01").unwrap();
    assert_eq!(mac["quarantines"].as_array().unwrap().len(), 0, "{mac}");

    // 2. Attempt 1.2 starts and old worker sends `{"exit": {"code": 0}}` without `cleanup`:
    //    must fail closed -> quarantine opens on mac-build-01 and reservation stays charged even
    //    after an observation omits 1.2.
    assert_eq!(
        http.post(format!("{}/v1/attempts/1.2/started", svc.base))
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.post(format!("{}/v1/attempts/1.2/finished", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&serde_json::json!({ "exit": { "code": 0 } }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    // Worker reports nothing live anymore; quarantine must still hold reservation 1.2.
    assert_eq!(
        http.post(format!("{}/v1/workers/mac-build-01/observe", svc.base))
            .bearer_auth(worker_mac_tok)
            .json(&healthy_observation())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let cap_after: Vec<serde_json::Value> = http
        .get(format!("{}/v1/capacity", svc.base))
        .bearer_auth(client_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mac = cap_after.iter().find(|m| m["machine"] == "mac-build-01").unwrap();
    assert_eq!(mac["ready"], serde_json::Value::Bool(false), "{mac}");
    assert_eq!(mac["quarantines"].as_array().unwrap().len(), 1, "{mac}");
    assert!(
        mac["problem"].as_str().unwrap().contains("quarantined"),
        "capacity problem must name quarantine: {mac}"
    );
    assert!(
        mac["reservations"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("1.2")),
        "quarantined reservation must stay charged: {mac}"
    );

    // Client and worker cannot clear quarantine; operator can and audit records credential name.
    for tok in [client_tok, worker_mac_tok] {
        assert_eq!(
            http.post(format!("{}/v1/machines/mac-build-01/quarantines/1.2/clear", svc.base))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let cleared = http
        .post(format!("{}/v1/machines/mac-build-01/quarantines/1.2/clear", svc.base))
        .bearer_auth(op_alice_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), StatusCode::OK);
    let mac_cleared: serde_json::Value = cleared.json().await.unwrap();
    assert_eq!(mac_cleared["ready"], serde_json::Value::Bool(true), "{mac_cleared}");
    assert_eq!(mac_cleared["quarantines"].as_array().unwrap().len(), 0, "{mac_cleared}");
    assert!(
        mac_cleared["reservations"].as_array().unwrap().is_empty(),
        "{mac_cleared}"
    );

    let audit = std::fs::read_to_string(svc.dir.path().join("data/quarantines.jsonl")).unwrap();
    let line: serde_json::Value = serde_json::from_str(audit.lines().last().unwrap()).unwrap();
    assert_eq!(
        line,
        serde_json::json!({ "machine": "mac-build-01", "attempt": "1.2", "operator": "operator-alice" })
    );
}
