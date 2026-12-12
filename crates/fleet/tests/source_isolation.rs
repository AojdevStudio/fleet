#![expect(clippy::unwrap_used, reason = "tests fail at the assertion site")]
//! One slow source and one failing source never hold up or blank the others.
//! Everything is a local fake: GitHub is a loopback server, SSH and Tailscale are in-process.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::extract::Query;
use axum::routing::get;
use chrono::Utc;
use fleet::desired::model::Host;
use fleet::desired::remote::RemoteError;
use fleet::engine::desired::{DesiredIo, SshTransportIdentity};
use fleet::engine::{Engine, MemorySecrets, SecretStore};
use fleet::machine::{MachineReport, MachineSource};
use fleet::model::{AppConfig, MachineConnection, OrgAuth, OrgConfig, RepoScope, TailnetPeer, TailnetSnapshot};
use fleet::runner_up::{PoolSource, fixture};
use serde_json::json;

mod common;
use common::serve;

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
"#;

/// Every SSH machine read fails, the way a machine that refuses connections does.
struct RefusingMachines;

impl MachineSource for RefusingMachines {
    fn inspect(&self, host: &Host) -> Result<MachineReport, RemoteError> {
        Err(RemoteError(format!("{}: ssh: connection refused", host.id)))
    }
}

struct GoodCoordinator;

impl PoolSource for GoodCoordinator {
    fn read(&self, _host: &Host, _script: &str) -> Result<String, RemoteError> {
        Ok(fixture::output())
    }
}

/// The jobs poll runs every 45 seconds. A poll still running after this long has no limit.
const JOBS_BOUND: Duration = Duration::from_secs(120);
/// Each slow GitHub answer stays under the client's 20-second request limit.
const SLOW_ANSWER: Duration = Duration::from_secs(19);
/// How far the test moves the paused clock at a time.
const STEP: Duration = Duration::from_millis(500);

/// Stops tokio's paused clock from jumping ahead on its own until dropped: a running blocking
/// task holds it, so loopback replies always land before the test moves the clock.
struct ClockHold(#[expect(dead_code, reason = "dropping it releases the blocking task")] std::sync::mpsc::Sender<()>);

fn hold_clock() -> ClockHold {
    let (release, released) = std::sync::mpsc::channel::<()>();
    drop(tokio::task::spawn_blocking(move || released.recv()));
    ClockHold(release)
}

/// Gives sockets real time to deliver what is in flight, without moving the paused clock.
async fn settle() {
    tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(5)))
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_slow_source_times_out_and_a_failing_one_never_holds_up_the_others() {
    let _clock = hold_clock();
    // GitHub answers at once, then every answer takes 19 seconds.
    let slow = Arc::new(AtomicBool::new(false));
    let answers = slow.clone();
    let app = Router::new().route(
        "/repos/{org}/{repo}/actions/runs",
        get(move |Query(_q): Query<HashMap<String, String>>| {
            let slow = answers.clone();
            async move {
                if slow.load(Ordering::SeqCst) {
                    tokio::time::sleep(SLOW_ANSWER).await;
                }
                Json(json!({"total_count": 0, "workflow_runs": []}))
            }
        }),
    );
    let base = serve(app).await;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("fleet.toml"), INVENTORY).unwrap();
    let config = AppConfig {
        orgs: vec![OrgConfig {
            login: "acme".into(),
            api_base: base,
            // A repository's run reads go out together, 4 repositories at a time: 32 of them
            // take 8 slow answers, 152 seconds, well past the 90-second job scan deadline.
            repo_scope: RepoScope::Selected {
                repos: (0..32).map(|n| format!("app-{n:02}")).collect(),
            },
            added_at: Utc::now(),
            auth: OrgAuth::Token,
            kind: Default::default(),
        }],
        ..Default::default()
    };
    std::fs::write(dir.path().join("config.json"), serde_json::to_vec(&config).unwrap()).unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    secrets.set("acme", "fake").unwrap();
    let tailscale_reads = Arc::new(AtomicUsize::new(0));
    let reads = tailscale_reads.clone();
    let engine = Engine::load(dir.path().join("config.json"), secrets)
        .unwrap()
        .with_tailscale_source(move || {
            reads.fetch_add(1, Ordering::SeqCst);
            async { Ok(TailnetSnapshot::default()) }
        })
        .with_machine_source(Arc::new(RefusingMachines))
        .with_pool_source(Arc::new(GoodCoordinator))
        .with_desired_io(DesiredIo {
            boundaries: Arc::new(|_, _| panic!("telemetry reads never use runner operations")),
            sleep: |_| panic!("no operation waits"),
            resolve_ssh_transport: Arc::new(|_| None),
        });
    engine
        .set_inventory_path(Some(dir.path().join("fleet.toml").display().to_string()))
        .unwrap();
    let engine = Arc::new(engine);

    engine.poll_github_jobs().await;
    let last_good = engine.view().orgs[0].jobs_as_of.expect("the first jobs read works");

    slow.store(true, Ordering::SeqCst);
    let jobs = tokio::spawn({
        let engine = engine.clone();
        async move { engine.poll_github_jobs().await }
    });
    settle().await;

    // While the jobs scan is still running, the other sources still read and record.
    engine.poll_tailscale().await;
    engine.poll_machines().await;
    engine.poll_pools().await;
    let started = Instant::now();
    let view = engine.view();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the view took {:?}",
        started.elapsed()
    );
    assert_eq!(tailscale_reads.load(Ordering::SeqCst), 1);
    assert!(view.tailnet.as_of.is_some() && view.tailnet.error.is_none());
    let pools = view.pools.expect("pools read while GitHub is slow");
    assert!(pools.checked_at.is_some() && pools.error.is_none(), "{:?}", pools.error);
    let coordinator = view
        .machines
        .iter()
        .find(|m| m.desired.as_ref().is_some_and(|d| d.host.id == "coordinator"))
        .unwrap();
    assert!(
        matches!(&coordinator.connection, MachineConnection::Error { detail } if detail.contains("connection refused")),
        "{:?}",
        coordinator.connection
    );
    assert!(!jobs.is_finished(), "the slow scan is still running");

    // The slow source ends in its own error and keeps its last good read and its age.
    let mut waited = Duration::ZERO;
    while !jobs.is_finished() && waited < JOBS_BOUND {
        tokio::time::advance(STEP).await;
        waited += STEP;
        settle().await;
    }
    assert!(
        jobs.is_finished(),
        "the GitHub jobs poll was still running after {JOBS_BOUND:?}, with no error shown"
    );
    jobs.await.unwrap();
    let org = &engine.view().orgs[0];
    assert_eq!(
        org.jobs_as_of,
        Some(last_good),
        "the last good read stays with its time"
    );
    let error = org.error.as_deref().expect("the slow scan reports an error");
    assert!(error.contains("didn't finish"), "{error}");
}

const MINI: &str = r#"
[organization]
name = "test"
url = "https://github.com/test"
runner_group = "test"

[[hosts]]
id = "mini"
platform = "darwin-arm64"
ssh = "mini-alias"
root = "~/gh-runners"
service_mode = "launchagent"
"#;

/// Counts SSH reads. Each one fails, which is enough to show it happened.
#[derive(Default)]
struct CountingMachines(AtomicUsize);

impl MachineSource for CountingMachines {
    fn inspect(&self, host: &Host) -> Result<MachineReport, RemoteError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(RemoteError(format!("{}: ssh: connection refused", host.id)))
    }
}

#[tokio::test]
async fn a_machine_last_seen_offline_is_still_read_while_tailscale_is_down() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("fleet.toml"), MINI).unwrap();
    let ssh = Arc::new(CountingMachines::default());
    let tailscale_up = Arc::new(AtomicBool::new(true));
    let up = tailscale_up.clone();
    let engine = Engine::load(dir.path().join("config.json"), Arc::new(MemorySecrets::default()))
        .unwrap()
        .with_machine_source(ssh.clone())
        .with_tailscale_source(move || {
            let up = up.load(Ordering::SeqCst);
            async move {
                if !up {
                    return Err("The Tailscale CLI didn't respond within 15 seconds.".into());
                }
                Ok(TailnetSnapshot {
                    magic_dns: true,
                    peers: vec![TailnetPeer {
                        node_id: "nMini".into(),
                        hostname: "mini".into(),
                        dns_name: Some("mini.example.ts.net".into()),
                        os: "macOS".into(),
                        ips: vec![],
                        online: false,
                        last_seen: None,
                        tags: vec![],
                        ssh_host_keys: vec![],
                    }],
                    ..Default::default()
                })
            }
        })
        .with_desired_io(DesiredIo {
            boundaries: Arc::new(|_, _| panic!("telemetry reads never use runner operations")),
            sleep: |_| panic!("no operation waits"),
            resolve_ssh_transport: Arc::new(|target| {
                (target == "mini-alias")
                    .then(|| SshTransportIdentity::from_config("hostname mini.example.ts.net\nport 22\nuser ci\n"))
                    .flatten()
            }),
        });
    engine
        .set_inventory_path(Some(dir.path().join("fleet.toml").display().to_string()))
        .unwrap();

    // A current read says the machine is offline, so no SSH read starts.
    engine.poll_tailscale().await;
    engine.poll_machines().await;
    assert_eq!(ssh.0.load(Ordering::SeqCst), 0);

    // Tailscale goes down. Its old "offline" can't keep the machine from being read.
    tailscale_up.store(false, Ordering::SeqCst);
    engine.poll_tailscale().await;
    engine.poll_machines().await;
    assert_eq!(
        ssh.0.load(Ordering::SeqCst),
        1,
        "a stale Tailscale read stopped the machine check"
    );
}

/// Reads of `off-*` hosts hang until the test lets them go. Other hosts answer at once.
struct HangingOffline {
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    healthy_read: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl MachineSource for HangingOffline {
    fn inspect(&self, host: &Host) -> Result<MachineReport, RemoteError> {
        if host.id.starts_with("off-") {
            // Each hung read waits for the end of the test.
            let _ = self.release.lock().unwrap().recv();
        } else if let Some(read) = self.healthy_read.lock().unwrap().take() {
            let _ = read.send(());
        }
        Err(RemoteError(format!("{}: ssh: connection refused", host.id)))
    }
}

fn peer(name: &str, online: bool) -> TailnetPeer {
    TailnetPeer {
        node_id: format!("n-{name}"),
        hostname: name.into(),
        dns_name: Some(format!("{name}.example.ts.net")),
        os: "macOS".into(),
        ips: vec![],
        online,
        last_seen: None,
        tags: vec![],
        ssh_host_keys: vec![],
    }
}

#[tokio::test]
async fn machines_last_seen_offline_never_take_every_ssh_slot_while_tailscale_is_down() {
    // The healthy machine sorts after the four that were last seen offline.
    let names = ["off-1", "off-2", "off-3", "off-4", "web"];
    let mut inventory =
        String::from("[organization]\nname = \"test\"\nurl = \"https://github.com/test\"\nrunner_group = \"test\"\n");
    for name in names {
        inventory.push_str(&format!(
            "\n[[hosts]]\nid = \"{name}\"\nplatform = \"darwin-arm64\"\nssh = \"{name}-alias\"\nroot = \"~/gh-runners\"\nservice_mode = \"launchagent\"\n"
        ));
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("fleet.toml"), inventory).unwrap();
    let (let_go, release) = std::sync::mpsc::channel();
    let (healthy_read, read) = std::sync::mpsc::channel();
    let ssh = Arc::new(HangingOffline {
        release: Mutex::new(release),
        healthy_read: Mutex::new(Some(healthy_read)),
    });
    let tailscale_up = Arc::new(AtomicBool::new(true));
    let up = tailscale_up.clone();
    let engine = Engine::load(dir.path().join("config.json"), Arc::new(MemorySecrets::default()))
        .unwrap()
        .with_machine_source(ssh)
        .with_tailscale_source(move || {
            let up = up.load(Ordering::SeqCst);
            async move {
                if !up {
                    return Err("The Tailscale CLI didn't respond within 15 seconds.".into());
                }
                Ok(TailnetSnapshot {
                    magic_dns: true,
                    peers: names.iter().map(|n| peer(n, !n.starts_with("off-"))).collect(),
                    ..Default::default()
                })
            }
        })
        .with_desired_io(DesiredIo {
            boundaries: Arc::new(|_, _| panic!("telemetry reads never use runner operations")),
            sleep: |_| panic!("no operation waits"),
            resolve_ssh_transport: Arc::new(|target| {
                let name = target.strip_suffix("-alias")?;
                SshTransportIdentity::from_config(&format!("hostname {name}.example.ts.net\nport 22\nuser ci\n"))
            }),
        });
    engine
        .set_inventory_path(Some(dir.path().join("fleet.toml").display().to_string()))
        .unwrap();
    let engine = Arc::new(engine);
    engine.poll_tailscale().await;
    tailscale_up.store(false, Ordering::SeqCst);
    engine.poll_tailscale().await;

    let poll = tokio::spawn({
        let engine = engine.clone();
        async move { engine.poll_machines().await }
    });
    let healthy_started = tokio::task::spawn_blocking(move || read.recv_timeout(Duration::from_secs(5)))
        .await
        .unwrap();
    drop(let_go);
    poll.await.unwrap();
    assert!(
        healthy_started.is_ok(),
        "four machines last seen offline held every SSH slot, so the healthy machine was never read"
    );
}
