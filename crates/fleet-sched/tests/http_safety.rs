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
    ClassName, IdempotencyKey, JobSpec, LoadPerCore, MachineId, Mib, MilliCores, Observation, Pressure, Principal,
    Priority, RetryClass, Submitter, Usage, Volume,
};
use fleet_sched::service::{load_credentials, serve_on};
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

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

#[tokio::test]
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
    let handle = tokio::spawn(async move {
        let _ = serve_on(listener, config).await;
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

/// Independent hand-written expected policy for all 25 `/v1` routes as literal data.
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

// Both tests below exist because each closes a gap the other cannot. Black-box HTTP probes prove
// the live `/v1` router rejects unknown paths, wrong methods, and trailing-slash variants with
// 404 or 405, but cannot guess every path string someone might mount. The source-level guard
// closes that gap by checking every source file in `crates/fleet-sched/src` so no router mount
// can bypass the single exhaustive `routes::router()` builder.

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

    let probes: Vec<(reqwest::Method, String)> = vec![
        // Unknown paths under /v1.
        (reqwest::Method::GET, "/v1/unknown".to_owned()),
        (reqwest::Method::POST, "/v1/unknown".to_owned()),
        (reqwest::Method::GET, "/v1/health".to_owned()),
        (reqwest::Method::GET, "/v1/admin".to_owned()),
        // Paths under /v1 that would only exist if someone mounted an unlisted endpoint.
        (reqwest::Method::GET, "/v1/x".to_owned()),
        (reqwest::Method::GET, "/v1/extra".to_owned()),
        (reqwest::Method::GET, "/v1/debug".to_owned()),
        (reqwest::Method::GET, "/v1/metrics".to_owned()),
        // Known paths with unlisted HTTP methods.
        (reqwest::Method::DELETE, "/v1/jobs".to_owned()),
        (reqwest::Method::PUT, "/v1/jobs".to_owned()),
        (reqwest::Method::PATCH, "/v1/jobs".to_owned()),
        (reqwest::Method::POST, "/v1/capacity".to_owned()),
        (reqwest::Method::PUT, "/v1/capacity".to_owned()),
        (reqwest::Method::POST, "/v1/classes".to_owned()),
        (reqwest::Method::DELETE, "/v1/threads".to_owned()),
        (reqwest::Method::PUT, "/v1/threads".to_owned()),
        (reqwest::Method::POST, format!("/v1/bundles/{commit}")),
        (reqwest::Method::DELETE, format!("/v1/bundles/{commit}")),
        (reqwest::Method::GET, "/v1/jobs/1/cancel".to_owned()),
        (reqwest::Method::GET, "/v1/jobs/1/resolve".to_owned()),
        (reqwest::Method::DELETE, "/v1/jobs/1".to_owned()),
        (reqwest::Method::POST, "/v1/workers/mac-build-01/settings".to_owned()),
        (reqwest::Method::GET, "/v1/workers/mac-build-01/observe".to_owned()),
        (reqwest::Method::GET, "/v1/attempts/1.1/started".to_owned()),
        // Trailing-slash variants of known paths.
        (reqwest::Method::GET, "/v1/jobs/".to_owned()),
        (reqwest::Method::POST, "/v1/jobs/".to_owned()),
        (reqwest::Method::GET, "/v1/capacity/".to_owned()),
        (reqwest::Method::GET, "/v1/classes/".to_owned()),
        (reqwest::Method::GET, "/v1/threads/".to_owned()),
        (reqwest::Method::POST, "/v1/threads/".to_owned()),
    ];

    for (method, path) in probes {
        let resp = http
            .request(method.clone(), format!("{}{path}", svc.base))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap();
        assert!(
            matches!(resp.status(), StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED),
            "unlisted endpoint {method} {path} must return 404 or 405, got {}",
            resp.status()
        );
    }
}

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Strips `//` and nested `/* ... */` comments outside string literals while preserving newlines.
fn strip_rust_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        // Line comment.
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Nested block comment.
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            continue;
        }
        // Raw string literal: r"...", r#"..."#, br"...", br#"..."#
        let raw_start = if bytes[i] == b'r' {
            Some(i + 1)
        } else if bytes[i] == b'b' && i + 1 < bytes.len() && bytes[i + 1] == b'r' {
            Some(i + 2)
        } else {
            None
        };
        if let Some(mut j) = raw_start {
            let mut hashes = 0usize;
            while j < bytes.len() && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                out.push_str(&src[i..=j]);
                i = j + 1;
                while i < bytes.len() {
                    let ch = src[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                    if ch == '"' && bytes[i..].starts_with(&vec![b'#'; hashes]) {
                        for _ in 0..hashes {
                            out.push('#');
                        }
                        i += hashes;
                        break;
                    }
                }
                continue;
            }
        }
        // Normal string literal.
        if bytes[i] == b'"' {
            out.push('"');
            i += 1;
            while i < bytes.len() {
                let ch = src[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == '\\' && i < bytes.len() {
                    let escaped = src[i..].chars().next().unwrap();
                    out.push(escaped);
                    i += escaped.len_utf8();
                } else if ch == '"' {
                    break;
                }
            }
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Finds every Axum router mount call (`.route(`, `.nest(`, `.merge(`, `.route_service(`,
/// `.nest_service(`, `.fallback(`, `.fallback_service(`) in comment-stripped Rust code.
fn find_router_mount_calls(code: &str) -> Vec<(usize, &'static str, String)> {
    const METHODS: &[&str] = &[
        "route_service",
        "nest_service",
        "fallback_service",
        "route",
        "nest",
        "merge",
        "fallback",
    ];
    let bytes = code.as_bytes();
    let mut hits = Vec::new();
    let mut line = 1usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if bytes[i] == b'.' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            for &method in METHODS {
                if code[j..].starts_with(method) {
                    let after = j + method.len();
                    let mut k = after;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if k < bytes.len() && bytes[k] == b'(' {
                        let snippet: String = code[k..].chars().take(80).collect();
                        hits.push((line, method, snippet.replace('\n', " ")));
                        break;
                    }
                }
            }
        }
        let ch = code[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    hits
}

/// Extracts the byte span `(start, end)` of `fn router()` in `routes.rs` by brace matching.
fn router_fn_span(code: &str) -> (usize, usize) {
    let start = code
        .find("pub(super) fn router()")
        .expect("routes.rs must define pub(super) fn router()");
    let open = code[start..].find('{').expect("router() must have a body") + start;
    let mut depth = 0usize;
    let mut i = open;
    let bytes = code.as_bytes();
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return (start, i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unclosed brace in routes::router()");
}

#[test]
fn v1_router_has_single_builder_and_no_unlisted_mounts() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_root, &mut files);
    assert!(!files.is_empty());

    let mut saw_routes_rs = false;
    let mut saw_service_mod = false;

    for file in files {
        let rel = file.strip_prefix(&src_root).unwrap().to_str().unwrap();
        let raw = std::fs::read_to_string(&file).unwrap();
        let stripped = strip_rust_comments(&raw);

        if rel == "service/routes.rs" {
            saw_routes_rs = true;
            let (start, end) = router_fn_span(&stripped);
            let builder = &stripped[start..end];
            let outside = format!("{}\n{}", &stripped[..start], &stripped[end..]);

            let outside_calls = find_router_mount_calls(&outside);
            assert!(
                outside_calls.is_empty(),
                "routes.rs must not mount routes outside fn router(): {outside_calls:?}"
            );

            assert!(
                builder.contains("for &route in Route::ALL") && builder.contains("require_route_role(route,"),
                "routes::router() must mount every Route::ALL arm with require_route_role"
            );

            let inside_calls = find_router_mount_calls(builder);
            let route_calls: Vec<_> = inside_calls.iter().filter(|(_, m, _)| *m == "route").collect();
            let merge_calls: Vec<_> = inside_calls.iter().filter(|(_, m, _)| *m == "merge").collect();
            let other_calls: Vec<_> = inside_calls
                .iter()
                .filter(|(_, m, _)| !matches!(*m, "route" | "merge"))
                .collect();
            assert_eq!(
                route_calls.len(),
                1,
                "routes::router() must contain only the single loop .route(path, method_router) call, found: {route_calls:?}"
            );
            assert!(
                route_calls[0].2.starts_with("(path, method_router)"),
                "unexpected .route call inside routes::router(): {:?}",
                route_calls[0]
            );
            assert_eq!(
                merge_calls.len(),
                1,
                "routes::router() must contain only the single shared-path .merge(guarded) call, found: {merge_calls:?}"
            );
            assert!(
                other_calls.is_empty(),
                "routes::router() must not call .nest/.fallback/*_service: {other_calls:?}"
            );
        } else if rel == "service/mod.rs" {
            saw_service_mod = true;
            let calls = find_router_mount_calls(&stripped);
            assert_eq!(
                calls.len(),
                2,
                "service/mod.rs may only nest /v1 -> routes::router() and mount /health, found: {calls:?}"
            );
            assert!(
                calls
                    .iter()
                    .any(|(_, m, s)| *m == "nest" && s.contains("\"/v1\"") && s.contains("routes::router()")),
                "service/mod.rs must nest /v1 onto routes::router(): {calls:?}"
            );
            assert!(
                calls.iter().any(|(_, m, s)| *m == "route" && s.contains("\"/health\"")),
                "service/mod.rs may only mount /health outside /v1: {calls:?}"
            );
        } else {
            let calls = find_router_mount_calls(&stripped);
            assert!(
                calls.is_empty(),
                "{rel} must not mount routes on the HTTP router: {calls:?}"
            );
        }
    }

    assert!(saw_routes_rs && saw_service_mod);
}
