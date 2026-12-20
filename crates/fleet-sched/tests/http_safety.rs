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
use fleet_sched::core::auth::{HttpMethod, Role, Route};
use fleet_sched::core::{
    ClassName, CleanupOutcome, IdempotencyKey, JobSpec, LoadPerCore, MachineId, Mib, MilliCores, Observation, Pressure,
    Principal, Priority, RetryClass, Submitter, TrustClass, Usage, Volume,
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

async fn start_real_service(extra_toml: &str, token_files: &[(&str, &str)]) -> LiveService {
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

{extra_toml}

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

fn route_request(client: &reqwest::Client, base: &str, route: Route, machine: &str) -> reqwest::RequestBuilder {
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let path = route
        .path()
        .replace("{id}", "1")
        .replace("{index}", "0")
        .replace("{commit}", commit)
        .replace("{machine}", machine)
        .replace("{attempt}", "1.1");
    let url = format!("{base}/v1{path}");
    let req = match route.method() {
        HttpMethod::Get => client.get(url),
        HttpMethod::Post => client.post(url),
        HttpMethod::Put => client.put(url),
    };
    match route {
        Route::ThreadsHandle => req.json(&serde_json::json!({"op": "status", "key": "k"})),
        Route::JobsSubmit => req.json(&sample_job("probe-route-key", RetryClass::Idempotent)),
        Route::JobResolve => req.json(&serde_json::json!({"ran": true})),
        Route::WorkerObserve => req.json(&healthy_observation()),
        Route::AttemptFinished => req.json(&FinishedRequest {
            exit: fleet_sched::core::ExitStatus::Code(0),
            cleanup: Some(CleanupOutcome::Clean),
        }),
        Route::AttemptLog => req.body("line\n"),
        Route::AttemptArtifactsManifest => req.json(&ArtifactManifest::default()),
        Route::AttemptArtifactFile => {
            let body = b"artifact-bytes";
            let sha = hex::encode(Sha256::digest(body));
            req.query(&[("sha256", sha)]).body(body.as_slice())
        }
        Route::BundlePut => req.body("bundle-bytes"),
        Route::WorkerOrders => req.query(&[("wait_ms", "0")]),
        Route::JobWait | Route::JobLogs | Route::JobArtifacts => req.query(&[("wait_ms", "0")]),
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

    // Check every single route in Route::ALL against missing, empty, unknown, wrong roles, and
    // the matching role.
    let role_tokens = [
        (Role::Client, client_tok),
        (Role::Worker, worker_mac_tok),
        (Role::Operator, op_alice_tok),
    ];
    for &route in Route::ALL {
        // Missing token -> 401
        let no_auth = route_request(&http, &svc.base, route, "mac-build-01")
            .send()
            .await
            .unwrap();
        assert_eq!(
            no_auth.status(),
            StatusCode::UNAUTHORIZED,
            "{route:?} must reject missing token with 401"
        );

        // Empty bearer token -> 401
        let empty_auth = route_request(&http, &svc.base, route, "mac-build-01")
            .header("Authorization", "Bearer ")
            .send()
            .await
            .unwrap();
        assert_eq!(
            empty_auth.status(),
            StatusCode::UNAUTHORIZED,
            "{route:?} must reject empty bearer with 401"
        );

        // Unknown token -> 401
        let unknown_auth = route_request(&http, &svc.base, route, "mac-build-01")
            .bearer_auth("tok-totally-unknown-999")
            .send()
            .await
            .unwrap();
        assert_eq!(
            unknown_auth.status(),
            StatusCode::UNAUTHORIZED,
            "{route:?} must reject unknown token with 401"
        );

        for (role, tok) in role_tokens {
            let resp = route_request(&http, &svc.base, route, "mac-build-01")
                .bearer_auth(tok)
                .send()
                .await
                .unwrap();
            if role == route.required_role() {
                assert!(
                    !matches!(
                        resp.status(),
                        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
                    ),
                    "positive control failed for {route:?} with {role}: got {}",
                    resp.status()
                );
            } else {
                assert_eq!(
                    resp.status(),
                    StatusCode::FORBIDDEN,
                    "negative control failed for {route:?}: {role} must get 403, got {}",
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

    // 1. Worker routes: own machine accepted, other machine refused (403).
    for route in [Route::WorkerSettings, Route::WorkerObserve, Route::WorkerOrders] {
        let own = route_request(&http, &svc.base, route, "mac-build-01")
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap();
        assert!(own.status().is_success(), "{route:?} own machine: {}", own.status());

        let other = route_request(&http, &svc.base, route, "linux-build-01")
            .bearer_auth(worker_mac_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            other.status(),
            StatusCode::FORBIDDEN,
            "{route:?} other machine must be 403"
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

    // 3. Every attempt route for 1.1 must reject worker-linux (403) and accept worker-mac.
    for route in [
        Route::AttemptStarted,
        Route::AttemptHeartbeat,
        Route::AttemptLog,
        Route::AttemptArtifactFile,
        Route::AttemptArtifactsManifest,
        Route::AttemptFinished,
    ] {
        let wrong_worker = route_request(&http, &svc.base, route, "linux-build-01")
            .bearer_auth(worker_linux_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            wrong_worker.status(),
            StatusCode::FORBIDDEN,
            "worker-linux must be refused on mac-build-01's attempt for {route:?}"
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
    let svc = start_real_service(
        &format!("token_file = \"token\"\n{STANDARD_POLICY}"),
        &[("token", token)],
    )
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Every client route passes auth; every worker and operator route is refused with 403.
    for &route in Route::ALL {
        let resp = route_request(&http, &svc.base, route, "mac-build-01")
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        if route.required_role() == Role::Client {
            assert!(
                !matches!(
                    resp.status(),
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
                ),
                "legacy token must keep serving client route {route:?}, got {}",
                resp.status()
            );
        } else {
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "legacy token must be refused on non-client route {route:?}, got {}",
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
