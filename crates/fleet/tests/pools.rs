#![expect(clippy::unwrap_used, reason = "tests fail at the assertion site")]
//! runner-up pools read through a fake coordinator; nothing connects to a machine.

use std::sync::{Arc, Mutex};

use fleet::desired::model::Host;
use fleet::desired::remote::RemoteError;
use fleet::engine::desired::DesiredIo;
use fleet::engine::{Engine, MemorySecrets};
use fleet::runner_up::{PoolSource, fixture};

const INVENTORY: &str = r#"
[organization]
name = "test"
url = "https://github.com/test"
runner_group = "test"

[runner_up]
host = "coordinator"
config = "~/.config/runner-up/config.json"
pools = ["central-linux", "central-linux-kvm", "central-macos"]

[[hosts]]
id = "coordinator"
platform = "darwin-arm64"
ssh = "ci@192.0.2.20"
root = "~/gh-runners"
service_mode = "launchagent"

[[hosts]]
id = "ci-linux"
platform = "linux-x64"
ssh = "ci@192.0.2.10"
root = "~/gh-runners"
service_mode = "systemd"
"#;

#[derive(Default)]
struct FakeCoordinator {
    fail: Mutex<bool>,
    reads: Mutex<Vec<(String, String)>>,
}

impl PoolSource for FakeCoordinator {
    fn read(&self, host: &Host, script: &str) -> Result<String, RemoteError> {
        self.reads.lock().unwrap().push((host.id.clone(), script.to_string()));
        if *self.fail.lock().unwrap() {
            return Err(RemoteError("coordinator: ssh: connect timed out".into()));
        }
        Ok(fixture::output())
    }
}

fn engine(dir: &std::path::Path, source: Arc<FakeCoordinator>) -> Engine {
    std::fs::write(dir.join("fleet.toml"), INVENTORY).unwrap();
    let engine = Engine::load(dir.join("config.json"), Arc::new(MemorySecrets::default()))
        .unwrap()
        .with_pool_source(source)
        .with_desired_io(DesiredIo {
            boundaries: Arc::new(|_, _| panic!("pool reads never use runner operations")),
            sleep: |_| panic!("no operation waits"),
            resolve_ssh_transport: Arc::new(|_| None),
        });
    engine
        .set_inventory_path(Some(dir.join("fleet.toml").display().to_string()))
        .unwrap();
    engine
}

#[tokio::test]
async fn pools_come_from_the_coordinator_and_survive_a_failed_read() {
    let dir = tempfile::tempdir().unwrap();
    let source = Arc::new(FakeCoordinator::default());
    let engine = engine(dir.path(), source.clone());
    assert!(engine.view().pools.is_none(), "nothing is shown before the first read");

    engine.poll_pools().await;
    let pools = engine.view().pools.unwrap();
    assert_eq!(pools.coordinator, "coordinator");
    assert_eq!(pools.pools.len(), 3);
    assert_eq!(pools.places.len(), 5);
    assert_eq!(pools.tart_vms.as_ref().unwrap().len(), 2);
    let (host, script) = source.reads.lock().unwrap()[0].clone();
    assert_eq!(host, "coordinator");
    assert!(script.contains("status --config"));
    assert!(
        script.contains("tart list"),
        "the Mac coordinator lists its tart VMs in the same read"
    );

    *source.fail.lock().unwrap() = true;
    engine.poll_pools().await;
    let failed = engine.view().pools.unwrap();
    assert!(failed.error.unwrap().contains("connect timed out"));
    assert_eq!(failed.pools, pools.pools, "the last good read stays");
    assert_eq!(failed.checked_at, pools.checked_at);
}

#[tokio::test]
async fn disabled_hosts_are_never_read() {
    let dir = tempfile::tempdir().unwrap();
    let source = Arc::new(FakeCoordinator::default());
    let engine = engine(dir.path(), source.clone());
    let disabled = INVENTORY.replace("id = \"coordinator\"\n", "id = \"coordinator\"\nenabled = false\n");
    std::fs::write(dir.path().join("fleet.toml"), disabled).unwrap();
    engine.poll_pools().await;
    assert!(
        source.reads.lock().unwrap().is_empty(),
        "a disabled coordinator gets no SSH read"
    );
    let pools = engine.view().pools.unwrap();
    assert!(pools.error.unwrap().contains("is disabled"));

    // tart on another Mac that is disabled: the coordinator is read, the Mac is not.
    let tart_disabled = INVENTORY
        .replace("pools = [", "tart_host = \"mac\"\npools = [")
        .replace(
            "[[hosts]]\nid = \"ci-linux\"",
            "[[hosts]]\nid = \"mac\"\nplatform = \"darwin-arm64\"\nssh = \"ci@192.0.2.30\"\n\
             root = \"~/gh-runners\"\nservice_mode = \"launchagent\"\nenabled = false\n\n\
             [[hosts]]\nid = \"ci-linux\"",
        );
    std::fs::write(dir.path().join("fleet.toml"), tart_disabled).unwrap();
    engine.poll_pools().await;
    let reads = source.reads.lock().unwrap().clone();
    let hosts: Vec<&str> = reads.iter().map(|(h, _)| h.as_str()).collect();
    assert_eq!(hosts, vec!["coordinator"]);
    assert!(!reads[0].1.contains("tart list"), "tart lives on the disabled Mac");
}

/// A pool job can wait in a repository that isn't among the recent or listed ones, so the job scan reads
/// every repository the coordinator serves. The runner lists stay as they are.
#[tokio::test]
async fn the_job_scan_adds_the_repositories_the_coordinator_serves() {
    use axum::extract::{Path, State};
    use axum::{Json, Router, routing::get};
    use fleet::engine::SecretStore;
    use fleet::model::{AccountKind, AppConfig, OrgAuth, OrgConfig, RepoScope};
    use serde_json::json;

    type Seen = Arc<Mutex<Vec<String>>>;
    async fn read(
        State(seen): State<Seen>,
        Path((org, repo, what)): Path<(String, String, String)>,
    ) -> Json<serde_json::Value> {
        seen.lock().unwrap().push(format!("{what} {org}/{repo}"));
        // A repository without workflows would be skipped.
        let count = u32::from(what == "workflows");
        Json(json!({"total_count": count, "workflow_runs": [], "runners": []}))
    }
    let seen = Seen::default();
    let github = Router::new()
        .route(
            "/user/repos",
            get(|| async {
                Json(json!([{"name": "site", "full_name": "example/site", "owner": {"login": "example"}}]))
            }),
        )
        .route("/repos/{org}/{repo}/actions/{what}", get(read))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, github).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        orgs: vec![OrgConfig {
            login: "Example".into(),
            api_base: base,
            repo_scope: RepoScope::Recent { max_repos: 1 },
            added_at: chrono::Utc::now(),
            auth: OrgAuth::Token,
            kind: AccountKind::User,
        }],
        inventory_path: Some(dir.path().join("fleet.toml").display().to_string()),
        ..Default::default()
    };
    std::fs::write(dir.path().join("fleet.toml"), INVENTORY).unwrap();
    std::fs::write(dir.path().join("config.json"), serde_json::to_vec(&config).unwrap()).unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    secrets.set("example", "fake").unwrap();
    let engine = Engine::load(dir.path().join("config.json"), secrets)
        .unwrap()
        .with_pool_source(Arc::new(FakeCoordinator::default()));
    let scanned = |what: &str| {
        let mut repos: Vec<String> = seen.lock().unwrap().drain(..).filter(|r| r.starts_with(what)).collect();
        repos.sort();
        repos.dedup();
        repos
    };

    engine.poll_github_jobs().await;
    assert_eq!(
        scanned("runs"),
        ["runs Example/site"],
        "before the first coordinator read"
    );
    engine.poll_pools().await;
    engine.poll_github_jobs().await;
    assert_eq!(
        scanned("runs"),
        ["runs Example/app", "runs Example/ios", "runs Example/site"]
    );
    engine.poll_github_runners().await;
    assert_eq!(scanned("runners"), ["runners Example/site"]);

    // The same with the inventory's own list in place of the recent ones.
    let listed = format!("repositories = [\"example/tool\"]\n{INVENTORY}");
    std::fs::write(dir.path().join("fleet.toml"), listed).unwrap();
    engine.poll_github_jobs().await;
    let expected = ["app", "ios", "site", "tool"].map(|repo| format!("runs Example/{repo}"));
    assert_eq!(scanned("runs"), expected);
    engine.poll_github_runners().await;
    assert_eq!(scanned("runners"), ["runners Example/tool"]);
}
