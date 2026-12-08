#![expect(clippy::unwrap_used, reason = "tests fail at the assertion site")]
//! The Recording row through the real engine: a fake Slopalytics server on loopback and a fake
//! machine read. Nothing here contacts a real host or the real Slopalytics URL.

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use fleet::desired::model::Host;
use fleet::desired::remote::RemoteError;
use fleet::engine::desired::{DesiredIo, SshTransportIdentity};
use fleet::engine::{Engine, MemorySecrets};
use fleet::machine::{MachineReport, MachineSource, parse_inspection};
use fleet::model::{MachineView, TailnetPeer, TailnetSnapshot};
use fleet::recording::{CirroView, ProofView, RecordingEvidence, SlopalyticsMachine};
use serde_json::json;

const INVENTORY: &str = r#"
[organization]
name = "test"
url = "https://github.com/test"
runner_group = "test"
[[hosts]]
id = "mini"
platform = "darwin-arm64"
ssh = "mini-alias"
root = "~/gh-runners/test"
service_mode = "launchagent"
slopalytics = "aojdevlinux"
labels = ["fleet", "macos-build"]
runners = [{ name = "mini-01", directory = "runner-01" }]
"#;

struct FakeMachine;

impl MachineSource for FakeMachine {
    fn inspect(&self, host: &Host) -> Result<MachineReport, RemoteError> {
        parse_inspection(
            host,
            "RFM\tcirro\tok cirro 0.4.0 (751e388)\nRFM\tos\tmacos\nRFM_END\nRFM_RUNNERS\n\
             RF1\tmini-01\t/Users/ci/gh-runners/test/runner-01\ttrue\tactive\t2.329.0\n",
        )
    }
}

fn body(schema: &str) -> String {
    let machine = |key: SlopalyticsMachine| {
        json!({ "machine": key.as_str(), "scannedAt": "2026-12-07T09:30:00Z", "stale": false, "lastAttempt": null,
                "attempts": { "total": 0, "succeeded": 0, "failed": 0, "rejected": 0 } })
    };
    json!({
        "schema": schema, "generatedAt": "2026-12-07T10:00:00Z", "windowDays": 30, "staleAfterHours": 2,
        "machines": SlopalyticsMachine::ALL.map(machine),
        "evidence": { "attributedAt": null, "attributionStale": true, "total": {},
                      "byMachine": [{ "machine": "aojdevlinux", "uiPrs": 3, "withProof": 2, "unverified": 1, "rate": 0.66 }] }
    })
    .to_string()
}

/// Serves `/ok` and `/schema` bases. Every other path answers 404, as the API does before it ships.
async fn fake_slopalytics() -> String {
    let app = Router::new()
        .route("/ok/api/pr-evidence", get(|| async { body("pr-evidence-api/1") }))
        .route("/schema/api/pr-evidence", get(|| async { body("pr-evidence-api/2") }))
        .fallback(|| async { StatusCode::NOT_FOUND });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// An engine on [`INVENTORY`], with `slopalytics_url` in it when `url` is given.
fn engine(url: Option<&str>) -> (tempfile::TempDir, Engine) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleet.toml");
    let top = url.map(|u| format!("slopalytics_url = \"{u}\"\n")).unwrap_or_default();
    std::fs::write(&path, format!("{top}{INVENTORY}")).unwrap();
    let engine = Engine::load(dir.path().join("config.json"), Arc::new(MemorySecrets::default()))
        .unwrap()
        .with_machine_source(Arc::new(FakeMachine))
        .with_desired_io(DesiredIo {
            boundaries: Arc::new(|_, _| panic!("polling must not call runner operations or GitHub")),
            sleep: |_| panic!("no operation waits"),
            resolve_ssh_transport: Arc::new(|target| {
                (target == "mini-alias")
                    .then(|| SshTransportIdentity::from_config("hostname mini.demo.ts.net\nport 22\nuser fake-ci\n"))
                    .flatten()
            }),
        })
        .with_tailscale_source(|| async {
            Ok(TailnetSnapshot {
                magic_dns: true,
                peers: vec![TailnetPeer {
                    node_id: "nMini".into(),
                    hostname: "mini".into(),
                    dns_name: Some("mini.demo.ts.net".into()),
                    os: "macOS".into(),
                    ips: vec![],
                    online: true,
                    last_seen: None,
                    tags: vec![],
                    ssh_host_keys: vec![],
                }],
                ..Default::default()
            })
        });
    engine.set_inventory_path(Some(path.display().to_string())).unwrap();
    (dir, engine)
}

fn machine(engine: &Engine) -> MachineView {
    engine.view().machines.remove(0)
}

fn down_reason(evidence: RecordingEvidence) -> String {
    match evidence {
        RecordingEvidence::Down { reason, .. } => reason,
        other => panic!("expected the API to be down, got {other:?}"),
    }
}

#[tokio::test]
async fn the_row_follows_the_api_through_success_404_wrong_schema_and_no_answer() {
    let base = fake_slopalytics().await;
    let (_dir, engine) = engine(Some(&format!("{base}/ok/")));
    engine.poll_tailscale().await;
    engine.poll_machines().await;
    assert_eq!(machine(&engine).recording.evidence, RecordingEvidence::Pending);
    assert_eq!(
        machine(&engine).recording.cirro,
        CirroView::Installed {
            version: "0.4.0 (751e388)".into()
        }
    );

    // The inventory's URL.
    engine.poll_slopalytics().await;
    let RecordingEvidence::Current {
        scan_stale,
        attribution_stale,
        proof,
        ..
    } = machine(&engine).recording.evidence
    else {
        panic!("a good read shows current evidence");
    };
    // The body's times are fixed in the past, so both parts are older than 2 hours now.
    assert!(scan_stale && attribution_stale);
    assert_eq!(
        proof,
        ProofView::Counts {
            ui_prs: 3,
            with_proof: 2,
            unverified: 1,
            summary: "2 of 3 UI PRs with proof (1 unverified)".into(),
            rate: "66%".into(),
        }
    );

    // The setting overrides the inventory.
    engine.set_slopalytics_url(Some(base.clone())).unwrap();
    assert_eq!(machine(&engine).recording.evidence, RecordingEvidence::Pending);
    engine.poll_slopalytics().await;
    assert_eq!(
        down_reason(machine(&engine).recording.evidence),
        "The Slopalytics API answered HTTP 404."
    );

    engine.set_slopalytics_url(Some(format!("{base}/schema"))).unwrap();
    engine.poll_slopalytics().await;
    assert_eq!(
        down_reason(machine(&engine).recording.evidence),
        "The Slopalytics API sent schema \"pr-evidence-api/2\", not pr-evidence-api/1."
    );

    // A port nothing listens on: bind one, then let it go.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    engine.set_slopalytics_url(Some(format!("http://{closed}"))).unwrap();
    engine.poll_slopalytics().await;
    let reason = down_reason(machine(&engine).recording.evidence);
    assert!(reason.starts_with("Couldn't reach the Slopalytics API: "), "{reason}");

    // A blank setting falls back to the inventory's URL.
    engine.set_slopalytics_url(Some("  ".into())).unwrap();
    engine.poll_slopalytics().await;
    assert!(matches!(
        machine(&engine).recording.evidence,
        RecordingEvidence::Current { .. }
    ));
}

#[tokio::test]
async fn without_a_url_the_row_says_so() {
    let (_dir, engine) = engine(None);
    engine.poll_slopalytics().await;
    assert_eq!(
        down_reason(machine(&engine).recording.evidence),
        "No Slopalytics URL is set. Add slopalytics_url to the inventory (docs/FLEET.md)."
    );
}

#[tokio::test]
async fn demo_data_reads_slopalytics_only_when_its_url_is_set() {
    let base = fake_slopalytics().await;
    let (_dir, engine) = engine(None);
    assert!(engine.reads_slopalytics());
    engine.set_demo_mode(true).unwrap();
    assert!(!engine.reads_slopalytics());
    let studio = |engine: &Engine| {
        let view = engine.view();
        view.machines
            .into_iter()
            .find(|m| m.display_name == "studio")
            .unwrap()
            .recording
            .evidence
    };
    // The demo's own read: the studio machine has 4 of 5 UI PRs with proof.
    assert!(matches!(
        studio(&engine),
        RecordingEvidence::Current {
            proof: ProofView::Counts { ui_prs: 5, .. },
            ..
        }
    ));
    engine.set_slopalytics_url(Some(format!("{base}/ok"))).unwrap();
    assert!(engine.reads_slopalytics());
    engine.poll_slopalytics().await;
    // The live read replaces it: the fake server has no UI PRs for studio's machine.
    assert!(matches!(
        studio(&engine),
        RecordingEvidence::Current {
            proof: ProofView::NoUiPrs,
            ..
        }
    ));
}
