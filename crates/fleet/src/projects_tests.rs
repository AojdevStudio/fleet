//! The readiness rules over generated facts, and the real script against a throwaway home folder
//! with real Git repositories, a real T3 project store and a stand-in `t3` command.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use proptest::prelude::*;
use serde_json::json;

use super::*;
use crate::desired::process::{CommandError, CommandResult, CommandRunner, NonZeroExit, SubprocessRunner};

const FILE: &str = include_str!("../../../inventory/projects.example.toml");
const COMMIT: &str = "1111111111111111111111111111111111111111";

fn approved() -> Approved {
    Approved::parse(FILE).unwrap()
}

fn board(limit: u32, projects: &[&str], holds: u32) -> FleetBoard {
    let holds: BTreeMap<_, _> = (0..holds).map(|i| (i.to_string(), "env-studio")).collect();
    serde_json::from_value(json!({
        "nowMs": 1, "clockSkewMs": 0, "holds": holds, "providers": [], "requests": [],
        "policy": {
            "coresPerThread": 1, "mbPerThread": 1000, "holdTtlMs": 1000, "maxClockSkewMs": 1000, "providers": {},
            "hosts": {"studio": {"limit": limit, "environments": {
                "env-studio": {"limit": limit, "protectCores": 1, "protectMb": 1000, "projects": projects}
            }}}
        },
        "totals": {"requests": 0, "waiting": 0, "held": 0, "expired": 0, "finished": 0, "withdrawn": 0,
                   "ranLocally": 0, "futureDated": 0}
    }))
    .unwrap()
}

fn facts() -> impl Strategy<Value = Facts> {
    let origin = prop_oneof![
        Just(None),
        Just(Some("git@github.com:Acme/App.git".to_string())),
        Just(Some("https://github.com/acme/other".to_string())),
    ];
    let project = (any::<bool>(), origin.clone()).prop_map(|(archived, origin)| T3Project {
        root: "/work/somewhere".into(),
        archived,
        origin,
    });
    let state = prop_oneof![
        Just(PathState::Absent),
        Just(PathState::Repository),
        Just(PathState::Other)
    ];
    let checkout = (state, origin, 0..3u32, any::<bool>(), any::<bool>()).prop_map(
        |(state, origin, dirty, has_commit, readable)| Checkout {
            path: "/work/app".into(),
            state,
            origin,
            dirty,
            commit: readable.then(|| COMMIT.into()),
            has_commit,
            remote_error: (!readable).then(|| "denied".into()),
        },
    );
    (
        prop_oneof![4 => Just("env-studio"), 1 => Just("env-else")],
        prop::option::weighted(0.9, prop::option::of(any::<bool>())),
        any::<bool>(),
        prop::option::weighted(0.9, prop::collection::vec(project, 0..3)),
        prop_oneof![Just(5_000u64), Just(50_000)],
        checkout,
    )
        .prop_map(|(environment, places, model, projects, free_mb, checkout)| Facts {
            environment: Some(environment.into()),
            server: places.map(|places| Server {
                version: "1".into(),
                places,
            }),
            models: if model {
                vec!["codex/gpt-example".into()]
            } else {
                vec![]
            },
            projects,
            projects_error: None,
            free_mb,
            checkouts: BTreeMap::from([(Repository::parse("github.com/acme/app").unwrap(), checkout)]),
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 400, ..ProptestConfig::default() })]

    /// Ready means nothing is left to do or explain, every reason has a sentence, a reason that
    /// stops setup leaves no step, and changed files never decide anything.
    #[test]
    fn readiness_follows_the_facts(facts in facts(), limit in 0..3u32, allowed: bool, holds in 0..3u32) {
        let file = approved();
        let (project, machine) = (&file.projects[0], &file.machines[0]);
        let board = board(limit, if allowed { &["github.com/acme/app"] } else { &[] }, holds);
        let row = assess(project, machine, Ok(&facts), Ok(&board));
        prop_assert_eq!(row.ready, row.steps.is_empty() && row.reasons.is_empty());
        prop_assert_eq!(row.reasons.len(), row.explanation.len());
        prop_assert!(row.explanation.iter().all(|s| s.ends_with('.') || s.contains(':')));
        if row.reasons.iter().any(Reason::stops_setup) {
            prop_assert!(row.steps.is_empty());
        }
        let checkout = facts.checkouts.values().next().unwrap();
        let ours = |p: &&T3Project| p.origin.as_deref().and_then(Repository::parse).as_ref() == Some(&project.repository);
        let registered: Vec<_> = facts.projects.iter().flatten().filter(ours).collect();
        // The whole meaning of ready, stated from the facts.
        prop_assert_eq!(
            row.ready,
            facts.environment.as_deref() == Some("env-studio")
                && facts.server.as_ref().is_some_and(|s| s.places == Some(true))
                && !facts.models.is_empty()
                && registered.iter().any(|p| !p.archived)
                && facts.free_mb >= MIN_FREE_MB
                && checkout.state == PathState::Repository
                && checkout.origin.as_deref().and_then(Repository::parse).as_ref() == Some(&project.repository)
                && checkout.has_commit
                && checkout.remote_error.is_none()
                && allowed
                && holds < limit
        );
        // Setup never adds a project that someone archived.
        if !registered.is_empty() {
            prop_assert!(!row.steps.contains(&Step::AddToT3));
        }
        let mut edited = facts.clone();
        for checkout in edited.checkouts.values_mut() {
            checkout.dirty += 7;
        }
        let edited = assess(project, machine, Ok(&edited), Ok(&board));
        prop_assert_eq!((edited.ready, edited.steps, edited.reasons), (row.ready, row.steps, row.reasons));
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
        ("[broker]", "[broker]\nextra = 1", "unknown field"),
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
        let mut inside = vec!["/usr/bin/env".to_string(), format!("HOME={}", self.0.display())];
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
        home.store("create table projection_projects (workspace_root text, deleted_at text, archived_at text)");
        // Adds a row as T3 does, and refuses a folder it already has.
        home.write(
            ".local/bin/t3",
            r#"#!/usr/bin/env python3
import os, sqlite3, sys
c = sqlite3.connect(os.path.expanduser("~/.t3/userdata/statev2.sqlite"))
root = sys.argv[3]
if c.execute("select 1 from projection_projects where workspace_root = ?", [root]).fetchone():
    sys.exit("An active project already exists for '" + root + "'.")
c.execute("insert into projection_projects values (?, null, null)", [root])
c.commit()
"#,
        );
        home.shell("chmod +x .local/bin/t3");
        home.shell("git init -q -b main remote && cd remote && git commit -q --allow-empty -m one");
        let remote = home.0.join("remote").display().to_string();
        home.write(
            ".gitconfig",
            &format!("[url \"{remote}\"]\n\tinsteadOf = https://github.com/acme/app.git\n[user]\n\tname = t\n\temail = t@example.invalid\n"),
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
        self.with(|fleet, file| {
            let facts = fleet.read(file, &BTreeMap::new());
            assess_all(file, &facts, Ok(&board(2, &["github.com/acme/app"], 0))).remove(0)
        })
    }

    fn set_up(&self, row: Readiness) -> Outcome {
        self.with(|fleet, file| fleet.set_up(file, &[row]).remove(0))
    }

    fn with<T>(&self, act: impl FnOnce(&Fleet, &Approved) -> T) -> T {
        let mut file = approved();
        file.machines.truncate(1);
        file.machines[0].ssh = None;
        let client = RemoteClient::local(Arc::new(InHome(self.0.clone())), Duration::from_secs(20));
        act(
            &Fleet {
                remote: &client,
                local: &client,
            },
            &file,
        )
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
