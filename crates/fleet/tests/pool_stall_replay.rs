#![expect(clippy::unwrap_used, reason = "tests fail at the assertion site")]
//! Replays of CI stalls through the whole engine: a fake GitHub, a fake runner-up coordinator, and
//! what the user then sees. Names are fictional. The shapes (which jobs waited, how long, what the
//! coordinator listed and which places were free) follow real stalls.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Duration, Utc};
use fleet::desired::model::Host;
use fleet::desired::remote::RemoteError;
use fleet::engine::desired::DesiredIo;
use fleet::engine::{Engine, MemorySecrets, SecretStore};
use fleet::model::{AccountKind, AppConfig, FleetView, OrgAuth, OrgConfig, RepoScope};
use fleet::runner_up::PoolSource;
use serde_json::{Value, json};

mod common;

const LINUX: &str = "central-linux";
const KVM: &str = "central-linux-kvm";
const LINUX_PLACES: usize = 9;
const KVM_PLACES: usize = 5;

const INVENTORY: &str = r#"
[organization]
name = "acme"
url = "https://github.com/acme"
runner_group = "acme"

[runner_up]
host = "coordinator"
config = "~/.config/runner-up/config.json"

[[hosts]]
id = "coordinator"
platform = "linux-x64"
ssh = "ci@192.0.2.20"
root = "~/gh-runners"
service_mode = "systemd"
"#;

/// A job GitHub holds in its queue.
#[derive(Clone)]
struct Held {
    run: u64,
    repo: &'static str,
    pool: &'static str,
    name: String,
    minutes: i64,
}

fn held(run: u64, repo: &'static str, pool: &'static str, name: impl Into<String>, minutes: i64) -> Held {
    Held {
        run,
        repo,
        pool,
        name: name.into(),
        minutes,
    }
}

/// What the coordinator says a place does.
#[derive(Clone)]
struct Work {
    repo: &'static str,
    name: String,
    /// Whether GitHub agrees that this place's runner has a job in progress.
    in_progress: bool,
}

/// One moment: GitHub's queue, and the coordinator's own list.
#[derive(Clone, Default)]
struct Moment {
    held: Vec<Held>,
    listed: Vec<Held>,
    busy: BTreeMap<String, Work>,
}

fn places() -> impl Iterator<Item = (String, &'static str)> {
    (1..=LINUX_PLACES)
        .map(|n| (format!("ci-linux-{n}"), LINUX))
        .chain((1..=KVM_PLACES).map(|n| (format!("ci-kvm-{n}"), KVM)))
}

impl Moment {
    /// Every place runs one of another repository's jobs.
    fn every_place_busy(mut self, in_progress: bool) -> Self {
        for (n, (place, _)) in places().enumerate() {
            let name = format!("shard ({n})");
            self.busy.insert(
                place,
                Work {
                    repo: "acme/api",
                    name,
                    in_progress,
                },
            );
        }
        self
    }

    fn coordinator_output(&self) -> String {
        let mut out = String::new();
        for (place, _) in places() {
            let state = self.busy.get(&place).map_or("free".to_string(), |w| {
                format!("busy (job): {} {:?} running", w.repo, w.name)
            });
            writeln!(out, "place {place} on ci-linux (docker, 2 cores, 3072 MB) {state}").unwrap();
        }
        for job in &self.listed {
            let since = (Utc::now() - Duration::minutes(job.minutes)).to_rfc3339();
            writeln!(out, "waiting {} {} {:?} since {since}", job.repo, job.pool, job.name).unwrap();
        }
        let places: Vec<Value> = places()
            .map(|(id, pool)| json!({"id": id, "provider": "docker", "pools": [pool]}))
            .collect();
        let config = json!({
            "pools": [{"label": LINUX}, {"label": KVM}],
            "machines": [{"name": "ci-linux", "ssh": ["ci@192.0.2.10"], "places": places}],
        });
        format!("{out}@@RUNNER_UP_CONFIG@@\n{config}\n")
    }

    /// GitHub's jobs as `(run, job)`: the held ones, then what runs in the places.
    fn github_jobs(&self) -> Vec<(u64, &'static str, Value)> {
        let queued = self.held.iter().enumerate().map(|(n, job)| {
            let at = Utc::now() - Duration::minutes(job.minutes);
            let value = json!({"id": 1000 + n, "run_id": job.run, "name": job.name, "status": "queued",
                "labels": [job.pool], "created_at": at, "started_at": at});
            (job.run, job.repo, value)
        });
        let running = self
            .busy
            .iter()
            .enumerate()
            .filter(|(_, (_, w))| w.in_progress)
            .map(|(n, (place, w))| {
                let run = 5000 + n as u64;
                let at = Utc::now() - Duration::minutes(3);
                let value = json!({"id": 6000 + n, "run_id": run, "name": w.name, "status": "in_progress",
                "labels": [pool_of(place)], "created_at": at, "started_at": at,
                "runner_id": 700 + n, "runner_name": format!("runner-up-{place}-17000000{n:02}")});
                (run, w.repo, value)
            });
        queued.chain(running).collect()
    }
}

fn pool_of(place: &str) -> &'static str {
    places().find(|(id, _)| id == place).unwrap().1
}

type World = Arc<Mutex<Moment>>;

struct FakeCoordinator(World);

impl PoolSource for FakeCoordinator {
    fn read(&self, _: &Host, _: &str) -> Result<String, RemoteError> {
        Ok(self.0.lock().unwrap().coordinator_output())
    }
}

async fn runs(
    State(world): State<World>,
    Path((org, repo)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let full = format!("{org}/{repo}");
    let mut ids: Vec<u64> = world
        .lock()
        .unwrap()
        .github_jobs()
        .iter()
        .filter(|(_, r, job)| *r == full && job["status"] == q["status"].as_str())
        .map(|(run, ..)| *run)
        .collect();
    ids.dedup();
    let runs: Vec<Value> = ids.iter().map(|id| json!({"id": id})).collect();
    Json(json!({"total_count": runs.len(), "workflow_runs": runs}))
}

async fn jobs(State(world): State<World>, Path((_, _, run)): Path<(String, String, u64)>) -> Json<Value> {
    let jobs = world.lock().unwrap().github_jobs();
    let jobs: Vec<Value> = jobs.into_iter().filter(|(r, ..)| *r == run).map(|(.., j)| j).collect();
    Json(json!({"total_count": jobs.len(), "jobs": jobs}))
}

/// GitHub lists a pool's one-job runners without labels.
async fn runners(State(world): State<World>, Path((org, repo)): Path<(String, String)>) -> Json<Value> {
    let mut list = vec![
        json!({"id": 1, "name": "build-mac-1", "status": "online", "busy": false,
        "labels": [{"name": "self-hosted"}, {"name": "macOS"}]}),
    ];
    for (_, r, job) in world.lock().unwrap().github_jobs() {
        if r == format!("{org}/{repo}") && job["status"] == "in_progress" {
            list.push(
                json!({"id": job["runner_id"], "name": job["runner_name"], "status": "online",
                "busy": true, "labels": []}),
            );
        }
    }
    Json(json!({"total_count": list.len(), "runners": list}))
}

struct Replay {
    world: World,
    engine: Engine,
    _dir: tempfile::TempDir,
}

impl Replay {
    async fn start(moment: Moment) -> Self {
        let world: World = Arc::new(Mutex::new(moment));
        let app = Router::new()
            .route("/repos/{org}/{repo}/actions/runs", get(runs))
            .route("/repos/{org}/{repo}/actions/runs/{run}/jobs", get(jobs))
            .route("/repos/{org}/{repo}/actions/runners", get(runners))
            .route("/repos/{org}/{repo}/pulls", get(|| async { Json(json!([])) }))
            .with_state(world.clone());
        let dir = tempfile::tempdir().unwrap();
        let inventory = dir.path().join("fleet.toml");
        std::fs::write(&inventory, INVENTORY).unwrap();
        let config = AppConfig {
            orgs: vec![OrgConfig {
                login: "acme".into(),
                api_base: common::serve(app).await,
                repo_scope: RepoScope::Selected {
                    repos: ["web", "api", "studio", "site"].map(String::from).to_vec(),
                },
                added_at: Utc::now(),
                auth: OrgAuth::Token,
                kind: AccountKind::User,
            }],
            inventory_path: Some(inventory.display().to_string()),
            ..Default::default()
        };
        let path = dir.path().join("config.json");
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        secrets.set("acme", "fake").unwrap();
        let engine = Engine::load(path, secrets)
            .unwrap()
            .with_pool_source(Arc::new(FakeCoordinator(world.clone())))
            .with_desired_io(DesiredIo {
                boundaries: Arc::new(|_, _| panic!("a replay never uses runner operations")),
                sleep: |_| panic!("no operation waits"),
                resolve_ssh_transport: Arc::new(|_| None),
            });
        Replay {
            world,
            engine,
            _dir: dir,
        }
    }

    async fn read_coordinator(&self) {
        self.engine.poll_pools().await;
    }

    async fn read_github(&self) -> FleetView {
        self.engine.poll_github_runners().await;
        self.engine.poll_github_jobs().await;
        self.engine.view()
    }

    /// Two coordinator reads, then a scan that shows GitHub still holds the jobs.
    async fn settle(&self) -> FleetView {
        self.read_coordinator().await;
        self.read_coordinator().await;
        self.read_github().await
    }
}

/// The pool issues as `(id, detail)`.
fn pool_issues(view: &FleetView) -> Vec<(&str, &str)> {
    view.issues
        .iter()
        .filter(|i| i.id.starts_with("pool:"))
        .map(|i| (i.id.as_str(), i.detail.as_str()))
        .collect()
}

/// Checks that each expected pool has one issue with its free places and its number of jobs.
fn assert_issues(replay: &str, view: &FleetView, expected: &[(&str, &str, &str)]) {
    let pools = view.pools.as_ref().unwrap();
    let shown: Vec<String> = pools
        .pools
        .iter()
        .map(|p| {
            format!(
                "{}: {} of {} places free, {} waiting",
                p.name, p.free, p.places, p.waiting_jobs
            )
        })
        .collect();
    let issues = pool_issues(view);
    let fits = issues.len() == expected.len()
        && expected.iter().zip(&issues).all(|((id, free, jobs), (got, detail))| {
            id == got && detail.contains(&format!("{free} places are free")) && detail.contains(jobs)
        });
    assert!(
        fits,
        "{replay}\n  expected issues: {expected:?}\n  Fleet's pool issues: {issues:?}\n  Fleet shows: {}; \
         queue lists {}, hides {} as not self-hosted; {} need attention",
        shown.join("; "),
        view.queue.jobs.len(),
        view.queue.other_queued,
        view.summary.attention,
    );
}

/// The coordinator hung: every place is free, it lists nothing, and jobs pile up at GitHub.
#[tokio::test]
async fn full_stall_raises_one_issue_for_each_pool() {
    let mut moment = Moment::default();
    for run in 1..=3 {
        for name in ["lint", "unit"] {
            moment
                .held
                .push(held(run, "acme/web", LINUX, name, 24 - run.cast_signed()));
        }
    }
    for n in 0..8 {
        moment
            .held
            .push(held(10, "acme/api", KVM, format!("browser ({n})"), 17));
    }
    let replay = Replay::start(moment).await;
    let view = replay.settle().await;
    assert_issues(
        "full stall",
        &view,
        &[
            ("pool:central-linux", "9 of 9", "6 jobs"),
            ("pool:central-linux-kvm", "5 of 5", "8 jobs"),
        ],
    );
}

/// The coordinator places other repositories' jobs and lists more, but never heard of one
/// repository's. The places are full, so free places say nothing.
fn partial_stall() -> Moment {
    let mut moment = Moment::default().every_place_busy(true);
    for n in 0..12 {
        moment.held.push(held(20 + n, "acme/web", LINUX, "unit", 14));
    }
    moment.listed.clone_from(&moment.held);
    for n in 0..8 {
        moment
            .held
            .push(held(40, "acme/studio", LINUX, format!("check ({n})"), 32));
    }
    for name in ["model", "model self-test"] {
        moment.held.push(held(41, "acme/studio", KVM, name, 32));
    }
    moment
}

#[tokio::test]
async fn partial_stall_raises_an_issue_for_only_the_jobs_nobody_heard_of() {
    let replay = Replay::start(partial_stall()).await;
    let view = replay.settle().await;
    assert_issues(
        "partial stall",
        &view,
        &[
            ("pool:central-linux", "0 of 9", "8 jobs"),
            ("pool:central-linux-kvm", "0 of 5", "2 jobs"),
        ],
    );
}

/// The coordinator hung while its status said every place runs a job. GitHub shows no job in
/// progress on any of them, and new jobs wait. Two of the new jobs share a repository and a name
/// with a stuck place, which is all the status prints, so those two can't be told apart.
#[tokio::test]
async fn every_place_stuck_on_busy_raises_an_issue() {
    let mut moment = Moment::default().every_place_busy(false);
    for (place, name) in [("ci-linux-1", "lint"), ("ci-linux-2", "unit")] {
        let work = moment.busy.get_mut(place).unwrap();
        (work.repo, work.name) = ("acme/web", name.into());
    }
    for run in 1..=3 {
        for name in ["lint", "unit"] {
            moment.held.push(held(run, "acme/web", LINUX, name, 15));
        }
    }
    moment.held.push(held(9, "acme/site", LINUX, "build", 12));
    let replay = Replay::start(moment).await;
    let view = replay.settle().await;
    assert_issues(
        "every place stuck on busy",
        &view,
        &[("pool:central-linux", "0 of 9", "5 jobs")],
    );
}

/// Every place really works, and jobs wait long past ten minutes in the coordinator's own list.
#[tokio::test]
async fn full_pool_raises_nothing() {
    let mut moment = Moment::default().every_place_busy(true);
    for run in 0..7 {
        for name in ["lint", "unit", "shard (0)"] {
            moment
                .held
                .push(held(run, "acme/api", LINUX, name, 11 + 9 * run.cast_signed()));
        }
    }
    moment.listed.clone_from(&moment.held);
    let replay = Replay::start(moment).await;
    for _ in 0..3 {
        let view = replay.settle().await;
        assert_issues("full pool", &view, &[]);
        assert_eq!(view.pools.unwrap().pools[0].waiting_jobs, 21);
    }
}

/// One read that misses a job is not enough, and a job the coordinator lists again is no issue.
#[tokio::test]
async fn an_issue_needs_two_reads_and_ends_when_the_jobs_are_listed() {
    let replay = Replay::start(partial_stall()).await;
    replay.read_coordinator().await;
    let view = replay.read_github().await;
    assert_issues("after one read", &view, &[]);
    replay.read_coordinator().await;
    assert_eq!(pool_issues(&replay.read_github().await).len(), 2, "after two reads");

    {
        let mut world = replay.world.lock().unwrap();
        world.listed = world.held.clone();
    }
    replay.read_coordinator().await;
    assert_issues("listed again, before the next GitHub scan", &replay.engine.view(), &[]);
    assert_issues("listed again", &replay.read_github().await, &[]);
}
