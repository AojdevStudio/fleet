//! The readiness rules over generated facts, and the real script against a throwaway home folder
//! with real Git repositories, a real T3 project store and a stand-in `t3` command.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use fleet_sched::core::board::{Board, Totals};
use fleet_sched::core::threads::{Inputs, Sample};
use proptest::prelude::*;
use serde_json::json;

use super::*;
use crate::desired::process::{CommandError, CommandResult, CommandRunner, NonZeroExit, SubprocessRunner};
use crate::desired::remote::Programs;
use crate::desired::testing::RecordingRunner;

const FILE: &str = include_str!("../../../inventory/projects.example.toml");
const COMMIT: &str = "1111111111111111111111111111111111111111";

/// 500 cases each. `PROPTEST_CASES` overrides that for a deeper run.
fn config() -> ProptestConfig {
    let base = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_some() {
        base
    } else {
        ProptestConfig { cases: 500, ..base }
    }
}

fn approved() -> Approved {
    Approved::parse(FILE).unwrap()
}

/// A broker's board. `env-other` shares the studio's host, as two VMs on one computer do.
#[derive(Debug, Clone)]
struct Service {
    host_limit: u32,
    limit: u32,
    allowed: bool,
    holds: u32,
    other_holds: u32,
    /// The cap on codex and its holds.
    codex: Option<(u32, u32)>,
    clock_skew_ms: u64,
}

const OPEN: Service = Service {
    host_limit: 2,
    limit: 2,
    allowed: true,
    holds: 0,
    other_holds: 0,
    codex: None,
    clock_skew_ms: 0,
};

impl Service {
    fn board(&self) -> Board {
        let held = |count: u32, id: &'static str| (0..count).map(move |i| (format!("{id}-{i}"), id));
        let holds: BTreeMap<_, _> = held(self.holds, "env-studio")
            .chain(held(self.other_holds, "env-other"))
            .collect();
        let projects = if self.allowed {
            vec!["github.com/acme/app"]
        } else {
            vec![]
        };
        let environment = |limit| json!({"limit": limit, "protect_cores": 1, "protect_mb": 1000, "projects": projects});
        let caps: BTreeMap<_, _> = self.codex.iter().map(|(limit, _)| ("codex", limit)).collect();
        let providers: Vec<_> = self
            .codex
            .iter()
            .map(|(limit, holds)| json!({"provider": "codex", "limit": limit, "holds": holds}))
            .collect();
        serde_json::from_value(json!({
            "now_ms": 1000, "clock_skew_ms": self.clock_skew_ms, "holds": holds, "providers": providers, "requests": [],
            "policy": {
                "cores_per_thread": 1, "mb_per_thread": 1000, "max_clock_skew_ms": 1000, "providers": caps,
                "hosts": {"studio": {"limit": self.host_limit, "environments": {
                    "env-studio": environment(self.limit), "env-other": environment(9)
                }}}
            },
            "totals": Totals::default(),
        }))
        .unwrap()
    }

    fn view(&self) -> FleetBoard {
        FleetBoard::from(&self.board())
    }
}

fn service() -> impl Strategy<Value = Service> {
    let cap = prop::option::of((0..3u32, 0..3u32));
    let skew = prop_oneof![3 => Just(0u64), 1 => Just(1000), 1 => Just(1001)];
    (0..3u32, 0..3u32, any::<bool>(), 0..3u32, 0..2u32, cap, skew).prop_map(
        |(host_limit, limit, allowed, holds, other_holds, codex, clock_skew_ms)| Service {
            host_limit,
            limit,
            allowed,
            holds,
            other_holds,
            codex,
            clock_skew_ms,
        },
    )
}

const OURS: &str = "git@github.com:Acme/App.git";
const THEIRS: &str = "https://github.com/acme/other";

fn remote() -> impl Strategy<Value = Option<String>> {
    prop_oneof![Just(None), Just(Some(OURS.to_string())), Just(Some(THEIRS.to_string()))]
}

fn facts() -> impl Strategy<Value = Facts> {
    let project = (
        prop_oneof![Just("/work/app"), Just("/work/copy")],
        any::<bool>(),
        remote(),
        remote(),
        prop::option::of(any::<bool>()),
    )
        .prop_map(|(root, archived, canonical, origin, codex)| T3Project {
            root: root.into(),
            unread: false,
            archived,
            canonical,
            origin,
            providers: codex.map(|on| ("codex".to_string(), on)).into_iter().collect(),
        });
    let state = prop_oneof![
        1 => Just(PathState::Absent),
        4 => Just(PathState::Repository),
        1 => Just(PathState::Other),
        1 => Just(PathState::Unread)
    ];
    let checkout = (
        state,
        remote(),
        remote(),
        0..3u32,
        any::<bool>(),
        prop::bool::weighted(0.8),
        prop_oneof![1 => Just(5_000u64), 4 => Just(50_000)],
    )
        .prop_map(
            |(state, canonical, origin, dirty, has_commit, readable, free_mb)| Checkout {
                path: "/work/app".into(),
                state,
                canonical,
                origin,
                dirty,
                commit: readable.then(|| COMMIT.into()),
                has_commit,
                free_mb,
                error: (!readable).then(|| "denied".into()),
            },
        );
    let providers = prop_oneof![
        4 => Just(vec![("codex".to_string(), vec!["gpt-example".to_string()])]),
        1 => Just(vec![("codex".to_string(), vec!["other".to_string()])]),
        1 => Just(vec![]),
    ];
    (
        prop_oneof![4 => Just("env-studio"), 1 => Just("env-else")],
        prop::option::weighted(
            0.9,
            prop_oneof![4 => Just(Some(true)), 1 => Just(Some(false)), 1 => Just(None)],
        ),
        prop::option::weighted(0.9, providers),
        prop::option::weighted(0.9, prop::collection::vec(project, 0..3)),
        checkout,
    )
        .prop_map(|(environment, places, providers, projects, checkout)| Facts {
            environment: Some(environment.into()),
            server: places.map(|places| Server {
                version: "1".into(),
                places,
            }),
            providers: providers.map(|p| p.into_iter().collect()),
            providers_unread: vec![],
            projects,
            error: Some("locked".into()),
            checkouts: BTreeMap::from([(Repository::parse("github.com/acme/app").unwrap(), checkout)]),
        })
}

/// Facts with nothing left to do or explain.
fn prepared() -> Facts {
    let ours = Some(OURS.to_string());
    Facts {
        environment: Some("env-studio".into()),
        server: Some(Server {
            version: "1".into(),
            places: Some(true),
        }),
        providers: Some(BTreeMap::from([("codex".into(), vec!["gpt-example".into()])])),
        providers_unread: vec![],
        projects: Some(vec![T3Project {
            root: "/work/app".into(),
            unread: false,
            archived: false,
            canonical: ours.clone(),
            origin: ours.clone(),
            providers: BTreeMap::new(),
        }]),
        error: None,
        checkouts: BTreeMap::from([(
            Repository::parse("github.com/acme/app").unwrap(),
            Checkout {
                path: "/work/app".into(),
                state: PathState::Repository,
                canonical: ours.clone(),
                origin: ours,
                dirty: 0,
                commit: Some(COMMIT.into()),
                has_commit: true,
                free_mb: 50_000,
                error: None,
            },
        )]),
    }
}

/// The project T3 would run placed work in, written from the rule in `automatic.patch`.
fn t3_project(facts: &Facts) -> Option<&T3Project> {
    let ours = |url: &Option<String>| url.as_deref() == Some(OURS);
    let live: Vec<_> = facts.projects.iter().flatten().filter(|p| !p.archived).collect();
    let canonical: Vec<_> = live.iter().filter(|p| ours(&p.canonical)).collect();
    let origin: Vec<_> = live.iter().filter(|p| ours(&p.origin)).collect();
    match (canonical.len(), origin.len()) {
        (1, _) => Some(canonical[0]),
        (0, 1) => Some(origin[0]),
        _ => None,
    }
}

proptest! {
    #![proptest_config(config())]

    /// Ready means nothing is left to do or explain, a reason that stops setup leaves no step, and
    /// changed files never decide anything.
    #[test]
    fn readiness_follows_the_facts(facts in facts()) {
        let file = approved();
        let (project, machine) = (&file.projects[0], &file.machines[0]);
        let board = OPEN.view();
        let row = assess(project, machine, Ok(&facts), Ok(&board));
        prop_assert_eq!(row.ready, row.steps.is_empty() && row.reasons.is_empty());
        prop_assert_eq!(row.reasons.len(), row.explanation.len());
        prop_assert_eq!(row.blocked, row.reasons.iter().any(Reason::stops_setup));
        prop_assert!(!row.blocked || row.steps.is_empty());
        let checkout = facts.checkouts.values().next().unwrap();
        let listed = facts.projects.iter().flatten();
        let chosen = t3_project(&facts);
        let ours = |url: &Option<String>| url.as_deref() == Some(OURS);
        prop_assert_eq!(
            row.ready,
            facts.environment.as_deref() == Some("env-studio")
                && facts.server.as_ref().is_some_and(|s| s.places == Some(true))
                && facts.providers.as_ref().is_some_and(|p| p.get("codex").is_some_and(|m| m[0] == "gpt-example"))
                && chosen.is_some_and(|p| p.root == "/work/app" && p.providers.get("codex") != Some(&false))
                && checkout.state == PathState::Repository
                && (ours(&checkout.canonical) || ours(&checkout.origin))
                && checkout.has_commit
                && checkout.error.is_none()
                && checkout.free_mb >= MIN_FREE_MB
        );
        // Setup never adds a project that someone archived, or a second one beside another folder's.
        if listed.clone().any(|p| ours(&p.canonical) || ours(&p.origin)) {
            prop_assert!(!row.steps.contains(&Step::AddToT3));
        }
        let mut edited = facts.clone();
        for checkout in edited.checkouts.values_mut() {
            checkout.dirty += 7;
        }
        let edited = assess(project, machine, Ok(&edited), Ok(&board));
        prop_assert_eq!((edited.ready, edited.steps, edited.reasons), (row.ready, row.steps, row.reasons));
    }

    /// A prepared machine is ready exactly when the broker's own rule would give an idle one work.
    #[test]
    fn readiness_agrees_with_the_brokers_own_decision(service in service()) {
        let file = approved();
        let board = service.board();
        let row = assess(&file.projects[0], &file.machines[0], Ok(&prepared()), Ok(&service.view()));
        let idle = Sample {
            at_ms: 1000,
            active: 0,
            cpu_count: 16,
            cpu_used_percent: 0,
            available_mb: 64_000,
            healthy: true,
            projects: BTreeMap::from([("github.com/acme/app".into(), "p".into())]),
            models: BTreeSet::from(["codex/gpt-example".into()]),
        };
        let decision = board.policy.decide(&Inputs {
            project: "github.com/acme/app",
            provider: "codex",
            model: "gpt-example",
            samples: &BTreeMap::from([("env-studio".into(), idle)]),
            held: &BTreeMap::from([("env-studio".into(), service.holds), ("env-other".into(), service.other_holds)]),
            provider_held: &service.codex.iter().map(|(_, holds)| ("codex".to_string(), *holds)).collect(),
            now: 1000,
            stale_ms: 15_000,
        });
        let gives = decision.target.is_some() && !board.policy.clock_skew_exceeded(board.clock_skew_ms);
        prop_assert_eq!(row.ready, gives, "{:?} against {:?}", row.reasons, decision.verdicts);
        prop_assert!(!row.blocked, "the broker's answer stopped setup: {:?}", row.reasons);
    }

    /// Every way to write a GitHub remote names the same repository. Nothing else parses.
    #[test]
    fn remotes_of_one_repository_share_a_key(owner in "[A-Za-z0-9][A-Za-z0-9-]{0,8}", name in "[A-Za-z0-9_][A-Za-z0-9_-]{0,8}") {
        let key = format!("github.com/{owner}/{name}").to_lowercase();
        for text in [
            format!("https://github.com/{owner}/{name}"),
            format!("https://github.com/{owner}/{name}.git"),
            format!("git@github.com:{owner}/{name}.git"),
            format!("ssh://git@github.com/{owner}/{name}"),
            key.clone(),
        ] {
            prop_assert_eq!(Repository::parse(&text).map(String::from), Some(key.clone()));
        }
        for text in [
            format!("https://example.com/{owner}/{name}"),
            format!("github.com/{owner}"),
            format!("github.com/{owner}/{name}/more"),
            format!("github.com/{owner}/../{name}"),
            format!("github.com/{owner}/{name};id"),
        ] {
            prop_assert_eq!(Repository::parse(&text), None);
        }
    }
}

#[test]
fn an_unread_machine_or_broker_is_a_reason_and_never_ready() {
    let file = approved();
    let (project, machine) = (&file.projects[0], &file.machines[0]);
    let row = assess(project, machine, Err("timed out"), Err("refused"));
    assert!(!row.ready && row.steps.is_empty());
    assert_eq!(
        row.explanation,
        [
            "This machine did not answer: timed out",
            "The Fleet service could not be read: refused"
        ]
    );
}

#[test]
fn the_approval_file_refuses_what_it_cannot_mean() {
    for (from, to, says) in [
        ("~/projects/app", "~/../app", "write a full path"),
        ("~/projects/app", "projects/app", "write a full path"),
        ("github.com/acme/app", "example.com/acme/app", "not a GitHub repository"),
        ("studio = \"~", "nowhere = \"~", "not in machines"),
        ("env-linux", "env-studio", "listed twice"),
        ("ssh = \"builder@linux", "ssh = \"-oProxyCommand=x", "not a host name"),
        ("models = [\"codex/gpt-example\"]", "models = []", "lists no model"),
        (
            "[broker]",
            "[broker]\nextra = 1",
            "line 5 is not what this file can hold",
        ),
    ] {
        assert!(FILE.contains(from), "{from}");
        let error = Approved::parse(&FILE.replacen(from, to, 1)).unwrap_err();
        assert!(error.contains(says), "{to}: {error}");
    }
}

/// A home folder with a T3 store, a stand-in `t3`, and `github.com/acme/app` served from disk.
struct Home(PathBuf);

/// Runs the real local command with this home folder.
struct InHome(PathBuf);

impl CommandRunner for InHome {
    fn run(
        &self,
        command: &[String],
        input: Option<&str>,
        timeout: Duration,
        non_zero: NonZeroExit,
    ) -> Result<CommandResult, CommandError> {
        // A test can put its own program first.
        let path = std::env::var("PATH").unwrap();
        let mut inside = vec![
            "/usr/bin/env".to_string(),
            format!("HOME={}", self.0.display()),
            format!("PATH={}/bin:{path}", self.0.display()),
        ];
        inside.extend_from_slice(command);
        SubprocessRunner.run(&inside, input, timeout, non_zero)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Home {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("fleet-projects-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let home = Self(root.canonicalize().unwrap());
        let version = home.0.join(".t3/runtime/versions/1.0");
        for dir in [
            &version,
            &home.0.join(".t3/userdata"),
            &home.0.join(".t3/caches"),
            &home.0.join(".local/bin"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        home.write(".t3/runtime/versions/1.0/t3", "build with t3_fleet_inspect inside");
        home.write(".t3/userdata/environment-id", "env-studio\n");
        home.write(
            ".t3/userdata/server-runtime.json",
            &json!({"pid": std::process::id(), "serverVersion": "1.0"}).to_string(),
        );
        home.write(
            ".t3/caches/codex.json",
            &json!({"instanceId": "codex", "status": "ready", "enabled": true, "auth": {"status": "authenticated"},
                    "models": [{"slug": "gpt-example"}]})
            .to_string(),
        );
        home.store("create table projection_projects (project_id text, workspace_root text, deleted_at text, archived_at text)");
        // Adds a row as T3 does, and refuses a folder it already has.
        home.write(
            ".local/bin/t3",
            r#"#!/usr/bin/env python3
import os, sqlite3, sys
c = sqlite3.connect(os.path.expanduser("~/.t3/userdata/statev2.sqlite"))
root = sys.argv[3]
row = c.execute("select archived_at from projection_projects where workspace_root = ?", [root]).fetchone()
if row and row[0] is None:
    sys.exit("An active project already exists for '" + root + "'.")
if row:
    c.execute("update projection_projects set archived_at = null where workspace_root = ?", [root])
else:
    c.execute("insert into projection_projects values ('p1', ?, null, null)", [root])
c.commit()
"#,
        );
        home.shell("chmod +x .local/bin/t3");
        home.shell("git init -q -b main remote && cd remote && git commit -q --allow-empty -m one");
        let remote = home.0.join("remote").display().to_string();
        home.write(
            ".gitconfig",
            &format!("[url \"file://{remote}\"]\n\tinsteadOf = https://github.com/acme/app.git\n[user]\n\tname = t\n\temail = t@example.invalid\n"),
        );
        home
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.0.join(path), text).unwrap();
    }

    fn shell(&self, script: &str) -> String {
        let out = Command::new("/bin/sh")
            .args(["-ec", script])
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .envs([
                ("GIT_AUTHOR_NAME", "t"),
                ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
                ("GIT_COMMITTER_NAME", "t"),
                ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{script}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn store(&self, sql: &str) {
        self.shell(&format!(
            "python3 -c 'import sqlite3,sys; c=sqlite3.connect(\".t3/userdata/statev2.sqlite\"); c.execute(sys.argv[1]); c.commit()' {}",
            sh_quote(sql)
        ));
    }

    fn assess(&self) -> Readiness {
        self.assess_at(&BTreeMap::new())
    }

    fn assess_at(&self, commits: &BTreeMap<Repository, String>) -> Readiness {
        self.with(|fleet, file| {
            let facts = fleet.read(file, commits);
            assess_all(file, &facts, Ok(&OPEN.view())).remove(0)
        })
    }

    fn set_up(&self, row: Readiness) -> Outcome {
        self.with(|fleet, file| fleet.set_up(file, &[row]).remove(0))
    }

    fn with<T>(&self, act: impl FnOnce(&Fleet, &Approved) -> T) -> T {
        let mut file = approved();
        file.machines.truncate(1);
        file.machines[0].ssh = None;
        let client = || RemoteClient::local(Arc::new(InHome(self.0.clone())), Duration::from_secs(20));
        let fleet = Fleet {
            remote: client(),
            local: client(),
        };
        act(&fleet, &file)
    }

    fn app(&self) -> PathBuf {
        self.0.join("projects/app")
    }
}

/// Every file, by path and content, plus HEAD and the refs.
fn picture(home: &Home, repo: &Path) -> String {
    home.shell(&format!(
        "cd {} && git status --porcelain && (cat *.txt 2>/dev/null || true); git rev-parse HEAD; git for-each-ref",
        sh_quote(&repo.display().to_string())
    ))
}

#[test]
fn setup_makes_a_bare_machine_ready_and_a_repeat_does_nothing() {
    let home = Home::new("bare");
    let before = home.assess();
    assert_eq!(
        (&before.steps[..], &before.reasons[..]),
        (&[Step::Clone, Step::AddToT3][..], &[][..])
    );
    assert!(!home.app().exists(), "the read changed the machine");

    let outcome = home.set_up(before.clone());
    assert_eq!((outcome.done, outcome.error), (vec![Step::Clone, Step::AddToT3], None));
    let after = home.assess();
    assert!(after.ready, "{after:?}");
    assert!(home.with(|fleet, file| fleet.set_up(file, &[after])).is_empty());

    // Two runs that read the same bare machine: the late one changes nothing and says so.
    let kept = picture(&home, &home.app());
    let late = home.set_up(before);
    assert_eq!(late.done, []);
    assert!(late.error.unwrap().contains("already at that path"));
    assert_eq!(picture(&home, &home.app()), kept);
    assert_eq!(home.shell("ls -A projects"), "app", "a partial clone was left behind");
}

#[test]
fn setup_fetches_the_commit_and_leaves_local_work_alone() {
    let home = Home::new("dirty");
    let first = home.assess();
    home.set_up(first);
    home.shell(
        "cd projects/app && git switch -q -c mine && echo edit > work.txt && git add work.txt && echo more > loose.txt",
    );
    let commit = home.shell("cd remote && git commit -q --allow-empty -m two && git rev-parse HEAD");
    let kept = picture(&home, &home.app());

    let behind = home.assess();
    assert_eq!((&behind.steps[..], behind.dirty), (&[Step::FetchCommit][..], 2));
    assert_eq!(behind.commit.as_deref(), Some(commit.as_str()));
    assert_eq!(home.set_up(behind).error, None);
    assert!(home.assess().ready);
    assert_eq!(picture(&home, &home.app()), kept);
}

#[test]
fn setup_leaves_other_folders_and_archived_projects_alone() {
    let home = Home::new("others");
    home.shell("mkdir -p projects/app && echo notes > projects/app/notes.txt");
    let taken = home.assess();
    assert!(
        taken.steps.is_empty() && matches!(taken.reasons[..], [Reason::PathTaken { .. }]),
        "{taken:?}"
    );

    home.shell("rm -r projects/app && git init -q projects/app && git -C projects/app remote add origin git@github.com:acme/other.git");
    let other = home.assess();
    assert!(
        other.steps.is_empty() && matches!(other.reasons[..], [Reason::OtherRepository { .. }, ..]),
        "{other:?}"
    );

    home.shell("rm -r projects/app");
    let bare = home.assess();
    home.set_up(bare);
    home.store("update projection_projects set archived_at = 'now'");
    let archived = home.assess();
    assert_eq!(
        (&archived.steps[..], &archived.reasons[..]),
        (&[][..], &[Reason::ArchivedInT3][..])
    );

    home.store(
        "update projection_projects set archived_at = null, workspace_root = replace(workspace_root, '/app', '/mine')",
    );
    home.shell("mv projects/app projects/mine");
    let moved = home.assess();
    assert!(moved.steps.is_empty(), "setup would make a second copy: {moved:?}");
    assert!(
        matches!(moved.reasons[..], [Reason::T3UsesOtherFolder { .. }]),
        "{moved:?}"
    );
}

#[test]
fn a_repository_that_asks_for_a_sign_in_is_explained_and_never_cloned() {
    let home = Home::new("denied");
    home.write(
        ".gitconfig",
        "[url \"/nowhere/at/all\"]\n\tinsteadOf = https://github.com/acme/app.git\n",
    );
    let row = home.assess();
    assert!(
        row.steps.is_empty() && matches!(row.reasons[..], [Reason::CannotReadRepository { .. }]),
        "{row:?}"
    );
}

#[test]
fn a_failed_clone_removes_only_what_it_made() {
    let home = Home::new("staging");
    let row = home.assess();
    // Names an earlier version used, and a folder and a link of someone's beside the target.
    home.shell("mkdir -p projects elsewhere && for i in $(seq 1 40); do mkdir projects/.app.fleet-$i; echo notes > projects/.app.fleet-$i/notes; done; ln -s ../elsewhere projects/link");
    let kept = home.shell("find projects elsewhere | sort");
    home.shell("mv remote gone");
    let failed = home.set_up(row.clone());
    assert_eq!(failed.done, []);
    assert!(failed.error.is_some());
    assert_eq!(home.shell("find projects elsewhere | sort"), kept);

    // A link at the target is something of someone's, even when it leads to an empty folder.
    home.shell("mv gone remote && ln -s ../elsewhere projects/app");
    assert!(home.set_up(row.clone()).error.unwrap().contains("already at that path"));
    assert_eq!(home.shell("ls -A elsewhere"), "");

    // So is an empty folder, which can be private.
    home.shell("rm projects/app && mkdir -m 700 projects/app");
    assert!(home.set_up(row).error.unwrap().contains("already at that path"));
    assert_eq!(
        home.shell("ls -A projects/app; ls -ld projects/app | cut -c1-10"),
        "drwx------"
    );
}

#[test]
fn a_late_setup_does_not_bring_back_an_archived_project() {
    let home = Home::new("late");
    let first = home.assess();
    home.set_up(first);
    home.store("delete from projection_projects");
    let plan = home.assess();
    assert_eq!(plan.steps, [Step::AddToT3]);
    // Someone adds and archives it after the plan was read.
    let root = home.app().display().to_string();
    home.store(&format!(
        "insert into projection_projects values ('p2', '{root}', null, 'now')"
    ));
    assert!(home.set_up(plan).error.unwrap().contains("archived"));
    assert_eq!(home.assess().reasons, [Reason::ArchivedInT3]);
}

#[test]
fn a_new_clone_holds_a_commit_that_no_branch_has() {
    let home = Home::new("pull");
    let commit = home.shell(
        "cd remote && git config uploadpack.allowAnySHA1InWant true && git switch -q -c side && git commit -q --allow-empty -m pull \
         && git update-ref refs/pull/7/head HEAD && git rev-parse HEAD && git switch -q main && git branch -q -D side",
    );
    let commits = BTreeMap::from([(Repository::parse("github.com/acme/app").unwrap(), commit.clone())]);
    let row = home.assess_at(&commits);
    assert_eq!(row.commit.as_deref(), Some(commit.as_str()));
    assert_eq!(home.set_up(row).error, None);
    assert!(home.assess_at(&commits).ready, "one setup was not enough");
}

#[test]
fn a_plan_downloads_nothing_into_a_partial_clone() {
    let home = Home::new("partial");
    home.shell(
        "git -C remote config uploadpack.allowFilter true && git -C remote config uploadpack.allowAnySHA1InWant true",
    );
    home.shell("mkdir projects && git clone -q --filter=blob:none file://$PWD/remote projects/app && git -C projects/app config remote.origin.url https://github.com/acme/app.git");
    let commit = home.shell("cd remote && git commit -q --allow-empty -m two && git rev-parse HEAD");
    let objects = "find projects/app/.git -type f | sort";
    let before = home.shell(objects);
    let row = home.assess();
    assert_eq!(
        (row.steps, row.commit),
        (vec![Step::FetchCommit, Step::AddToT3], Some(commit))
    );
    assert_eq!(home.shell(objects), before);
}

#[test]
fn a_failed_read_is_a_reason_and_never_an_empty_answer() {
    let home = Home::new("unread");
    let first = home.assess();
    home.set_up(first);
    assert!(home.assess().ready);

    // Another provider's bad file hides only that provider.
    home.write(".t3/caches/claudeAgent.json", "{");
    assert!(home.assess().ready);
    home.write(
        ".t3/caches/claudeAgent.json",
        r#"{"instanceId": "claudeAgent", "status": "ready", "enabled": true, "models": [{"slug": 7}]}"#,
    );
    assert!(home.assess().ready);
    home.write(".t3/caches/codex.json", "{");
    assert_eq!(home.assess().reasons, [Reason::ModelsUnread]);
    home.shell("rm .t3/caches/codex.json");
    assert_eq!(home.assess().reasons, [Reason::NoModel]);
    home.shell("rm -r .t3/caches");
    assert_eq!(home.assess().reasons, [Reason::ModelsUnread]);

    home.shell("echo broken > projects/app/.git/index");
    let row = home.assess();
    assert!(
        row.reasons.iter().any(|r| matches!(r, Reason::CheckoutUnread { .. })),
        "{row:?}"
    );
}

#[test]
fn no_error_repeats_a_sign_in() {
    let secret = "hunter2-example";
    for bad in [
        FILE.replacen(
            "ssh_transport = \"tailscale\"",
            &format!("ssh_transport = \"{secret}\""),
            1,
        ),
        FILE.replacen("models = [", &format!("{secret} = 1\nmodels = ["), 1),
        FILE.replacen("models = [\"codex/gpt-example\"]", &format!("models = \"{secret}\""), 1),
        FILE.replacen(
            "github.com/acme/app",
            &format!("https://me:{secret}@example.com/acme/app"),
            1,
        ),
        FILE.replacen("models = [", &format!("token = \"{secret}\"\nmodels = ["), 1),
        FILE.replacen("models = [", &format!("models = [{secret}"), 1),
    ] {
        let error = Approved::parse(&bad).unwrap_err();
        assert!(!error.contains(secret), "{error}");
    }
    let home = Home::new("secret");
    let first = home.assess();
    home.set_up(first);
    home.shell(&format!(
        "git -C projects/app config remote.origin.url https://me:p@{secret}@127.0.0.1:1/acme/app.git"
    ));
    let row = home.assess();
    assert!(!row.ready && !format!("{row:?}").contains(secret), "{row:?}");
}

#[test]
fn a_late_setup_adds_only_the_approved_repository_once() {
    let home = Home::new("moved");
    let first = home.assess();
    home.set_up(first);
    home.store("delete from projection_projects");
    let plan = home.assess();
    assert_eq!(plan.steps, [Step::AddToT3]);
    let listed = "python3 -c 'import sqlite3; print(sqlite3.connect(\".t3/userdata/statev2.sqlite\").execute(\"select count(*) from projection_projects\").fetchone()[0])'";

    let url = "git -C projects/app config remote.origin.url https://github.com/acme/";
    home.shell(&format!("{url}other.git"));
    assert!(home.set_up(plan.clone()).error.unwrap().contains("another repository"));
    assert_eq!(home.shell(listed), "0");

    home.shell(&format!("{url}app.git && cp -R projects/app projects/second"));
    let second = home.0.join("projects/second").display().to_string();
    home.store(&format!(
        "insert into projection_projects values ('p2', '{second}', null, null)"
    ));
    assert!(home.set_up(plan).error.unwrap().contains("projects/second"));
    assert_eq!(home.shell(listed), "1");
}

#[test]
fn a_checkout_git_cannot_read_never_hides_a_second_project() {
    let home = Home::new("hidden");
    let first = home.assess();
    home.set_up(first);
    home.shell("cp -R projects/app projects/second && echo '[broken' >> projects/second/.git/config");
    let second = home.0.join("projects/second").display().to_string();
    home.store(&format!(
        "insert into projection_projects values ('p2', '{second}', null, null)"
    ));
    assert!(matches!(home.assess().reasons[..], [Reason::CheckoutUnread { .. }]));
}

#[test]
fn the_first_of_several_addresses_decides_the_repository() {
    let home = Home::new("urls");
    let first = home.assess();
    home.set_up(first);
    // Git fetches from the first address. The approved one comes second here.
    home.shell("cd projects/app && git config remote.origin.url https://github.com/acme/other.git && git config --add remote.origin.url https://github.com/acme/app.git");
    let row = home.assess();
    assert!(
        !row.ready && row.reasons.iter().any(|r| matches!(r, Reason::OtherRepository { .. })),
        "{row:?}"
    );
}

#[test]
fn an_id_that_is_not_a_commit_publishes_nothing() {
    let home = Home::new("tree");
    home.shell("git -C remote config uploadpack.allowAnySHA1InWant true");
    let tree = home.shell("git -C remote rev-parse HEAD^{tree}");
    let commits = BTreeMap::from([(Repository::parse("github.com/acme/app").unwrap(), tree)]);
    let row = home.assess_at(&commits);
    let outcome = home.set_up(row);
    assert_eq!(outcome.done, []);
    assert!(outcome.error.is_some() && !home.app().exists());
    assert_eq!(home.shell("ls -A projects"), "");
}

#[test]
fn only_a_github_address_names_the_repository() {
    let home = Home::new("mirror");
    let first = home.assess();
    home.set_up(first);
    home.store("delete from projection_projects");
    let plan = home.assess();
    home.shell("git -C projects/app config remote.origin.url https://mirror.invalid/github.com/acme/app.git");
    assert!(home.set_up(plan).error.unwrap().contains("another repository"));
}

#[test]
fn a_closed_folder_never_hides_a_second_project() {
    let home = Home::new("closed");
    let first = home.assess();
    home.set_up(first);
    home.store("delete from projection_projects");
    let plan = home.assess();
    home.shell("cp -R projects/app projects/second && chmod 000 projects/second");
    let second = home.0.join("projects/second").display().to_string();
    home.store(&format!(
        "insert into projection_projects values ('p2', '{second}', null, null)"
    ));
    let (late, row) = (home.set_up(plan), home.assess());
    home.shell("chmod 700 projects/second");
    assert!(late.error.unwrap().contains("could not read"));
    assert!(
        row.reasons.iter().any(|r| matches!(r, Reason::CheckoutUnread { .. })),
        "{row:?}"
    );
}

#[test]
fn an_archive_made_while_setup_reads_the_folders_is_kept() {
    let home = Home::new("during");
    let first = home.assess();
    home.set_up(first);
    home.store("delete from projection_projects");
    home.shell("mkdir other");
    let other = home.0.join("other").display().to_string();
    home.store(&format!(
        "insert into projection_projects values ('p0', '{other}', null, null)"
    ));
    let plan = home.assess();
    assert_eq!(plan.steps, [Step::AddToT3]);
    // Git, when it reads the other folder, first archives the project, as a person could then.
    let git = home.shell("command -v git");
    let app = home.app().display().to_string();
    home.shell("mkdir bin");
    home.write(
        "bin/git",
        &format!(
            "#!/bin/sh\nif [ \"$2\" = '{other}' ]; then python3 -c 'import os, sqlite3; c = sqlite3.connect(os.path.expanduser(\"~/.t3/userdata/statev2.sqlite\")); c.execute(\"insert into projection_projects values (?, ?, null, ?)\", [\"p9\", \"{app}\", \"now\"]); c.commit()'; fi\nexec {git} \"$@\"\n"
        ),
    );
    home.shell("chmod +x bin/git");
    let late = home.set_up(plan);
    assert!(late.error.unwrap().contains("changed during setup"));
    home.shell("rm bin/git");
    assert_eq!(home.assess().reasons, [Reason::ArchivedInT3]);
}

#[test]
fn an_annotated_tag_is_not_the_commit_it_names() {
    let home = Home::new("tag");
    let tag = home
        .shell("cd remote && git config uploadpack.allowAnySHA1InWant true && git tag -a -m v1 v1 && git rev-parse v1");
    let commits = BTreeMap::from([(Repository::parse("github.com/acme/app").unwrap(), tag)]);
    let row = home.assess_at(&commits);
    let outcome = home.set_up(row);
    assert_eq!(outcome.done, []);
    assert!(outcome.error.is_some() && !home.app().exists());
}

#[test]
fn a_damaged_commit_does_not_count_as_held() {
    let home = Home::new("damaged");
    let first = home.assess();
    home.set_up(first);
    let commit = home.shell("cd projects/app && git commit-tree -m wanted HEAD^{tree}");
    let commits = BTreeMap::from([(Repository::parse("github.com/acme/app").unwrap(), commit.clone())]);
    assert!(home.assess_at(&commits).ready);
    let object = format!("projects/app/.git/objects/{}/{}", &commit[..2], &commit[2..]);
    home.shell(&format!("chmod u+w {object}"));
    let whole = std::fs::read(home.0.join(&object)).unwrap();
    std::fs::write(home.0.join(&object), &whole[..whole.len() - 8]).unwrap();
    let row = home.assess_at(&commits);
    assert!(!row.ready, "{row:?}");
}

#[test]
fn an_unread_machine_id_is_not_another_machine() {
    let home = Home::new("id");
    let first = home.assess();
    home.set_up(first);
    home.shell("rm .t3/userdata/environment-id");
    let row = home.assess();
    assert_eq!((&row.reasons[..], row.steps.len()), (&[Reason::MachineUnread][..], 0));
    home.write(".t3/userdata/environment-id", "env-else");
    assert_eq!(home.assess().reasons, [Reason::OtherMachine]);
}

/// Machines that never answer, with no real SSH.
fn silent_fleet() -> Fleet {
    let client = || RemoteClient::new(RecordingRunner::silent(), Duration::from_secs(1), Programs::default());
    Fleet {
        remote: client(),
        local: client(),
    }
}

const ONE_MACHINE: &str = r#"
[[machines]]
id = "far"
ssh = "far.example.invalid"
t3_environment = "env-studio"
[[projects]]
repository = "github.com/acme/app"
models = ["codex/gpt-example"]
checkouts = { far = "~/app" }
"#;

#[test]
fn the_page_never_takes_a_failure_for_an_answer() {
    let home = Home::new("page");
    let path = home.0.join("projects.toml");
    let missing = read_view(&path, &silent_fleet(), || {
        panic!("no file, so no question for the service")
    });
    assert!(matches!(missing, Ok(ProjectsView::NotSetUp { .. })));
    std::fs::write(&path, "broken").unwrap();
    let broken = read_view(&path, &silent_fleet(), || Ok(OPEN.view()));
    assert!(broken.unwrap_err().contains("line 1"));

    std::fs::write(&path, ONE_MACHINE).unwrap();
    let view = read_view(&path, &silent_fleet(), || Err("refused".into())).unwrap();
    let ProjectsView::Read { rows, path: named, .. } = view else {
        panic!("{view:?}")
    };
    assert_eq!(named, path.display().to_string());
    assert!(matches!(
        rows[0].reasons[..],
        [Reason::Unreachable { .. }, Reason::BrokerUnread { .. }]
    ));
    // A command on the page can run from any folder, so its file is never relative.
    let ProjectsView::NotSetUp { path } = read_view(Path::new("no/such.toml"), &silent_fleet(), || panic!()).unwrap()
    else {
        panic!("there is no such file")
    };
    assert!(Path::new(&path).is_absolute() && path.ends_with("no/such.toml"));
}

#[test]
fn an_answer_carries_its_settings_and_a_save_during_the_read_ends_it() {
    let home = Home::new("settings");
    let engine = Arc::new(
        crate::engine::Engine::load(
            home.0.join("config.json"),
            Arc::new(crate::engine::MemorySecrets::default()),
        )
        .unwrap(),
    );
    std::fs::write(home.0.join("projects.toml"), ONE_MACHINE).unwrap();
    let inventory = home.0.join("fleet.toml").display().to_string();
    engine.set_inventory_path(Some(inventory.clone())).unwrap();
    engine.set_demo_mode(false).unwrap();
    let read = engine.read_projects_with(&silent_fleet()).unwrap();
    assert_eq!(read.settings_revision, engine.view().settings_revision);
    assert!(matches!(read.view, ProjectsView::Read { .. }));

    // While a machine is asked, a person turns demo data on and off again.
    let during = engine.clone();
    let runner = RecordingRunner::new(move |_| {
        during.set_demo_mode(true).unwrap();
        during.set_demo_mode(false).unwrap();
        String::new()
    });
    let fleet = Fleet {
        remote: RemoteClient::new(runner, Duration::from_secs(1), Programs::default()),
        ..silent_fleet()
    };
    assert!(
        engine
            .read_projects_with(&fleet)
            .unwrap_err()
            .contains("settings changed")
    );

    // A setting that decides nothing here, such as how clear the window is, leaves the answer alone.
    let before = engine.view().settings_revision;
    engine
        .set_see_through(serde_json::from_value(json!(20)).unwrap())
        .unwrap();
    assert_eq!(engine.view().settings_revision, before);

    engine.set_demo_mode(true).unwrap();
    let demo = engine.read_projects_with(&silent_fleet()).unwrap();
    assert!(demo.settings_revision > read.settings_revision);
    assert_eq!(demo.settings_revision, engine.view().settings_revision);
}
