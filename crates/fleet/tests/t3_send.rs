//! Sending a stuck job or a Fleet finding to T3 Code through a *fake* `t3` (never the real CLI or
//! a real thread): the project is the checkout whose `origin` is the repository, then the
//! configured project, the inventory's fleet or homelab checkout, or the scratch folder. The brief
//! goes on stdin, and failures come back as sentences.

#![expect(clippy::unwrap_used, reason = "test fixtures fail the test loudly")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use fleet::t3::{
    T3Error, T3Handoff, T3Paths, find_checkout, issue_project, open_project, start_issue_thread, start_thread,
    thread_link,
};
use proptest::prelude::*;

/// A fake `t3`. `thread start` saves its arguments and stdin next to it, then runs `start`.
/// `thread show` runs `show`. `app` saves its arguments, then runs `app`.
fn fake(dir: &Path, start: &str, show: &str, app: &str) -> PathBuf {
    let path = dir.join("t3");
    let log = dir.join("t3-call");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n\
             'thread start') for a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{args}'\ncat > '{stdin}'\n{start} ;;\n\
             'thread show') {show} ;;\n\
             app\\ *) for a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{app_args}'\n{app} ;;\n\
             esac\n",
            args = log.with_extension("args").display(),
            stdin = log.with_extension("stdin").display(),
            app_args = dir.join("t3-app.args").display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn fake_t3(dir: &Path, reply: &str) -> PathBuf {
    fake(dir, reply, "exit 1", "exit 0")
}

/// Paths with no scratch folder, no T3 Code data and no home folder unless a test adds one.
fn paths(t3: PathBuf, projects: &Path) -> T3Paths {
    T3Paths {
        t3,
        projects: projects.to_path_buf(),
        scratch: projects.join("missing-scratch"),
        t3_home: projects.join("missing-t3-home"),
        home: None,
        start_timeout: Duration::from_secs(30),
    }
}

const STARTED: &str = r#"echo '{"threadId":"thread-1","projectId":"p1","runId":"r1"}'"#;

fn checkout(dir: &Path, remote: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", remote]);
}

fn started_args(bin: &Path) -> String {
    std::fs::read_to_string(bin.join("t3-call.args")).unwrap()
}

#[tokio::test]
async fn the_brief_goes_to_the_checkout_of_the_jobs_repository() {
    let bin = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    checkout(&projects.path().join("web"), "git@gitlab.com:acme-demo/web.git");
    checkout(&projects.path().join("a-other/web"), "git@github.com:other-org/web.git");
    checkout(
        &projects.path().join("acme/web"),
        "https://github.com/Acme-Demo/web.git",
    );
    let paths = paths(fake_t3(bin.path(), STARTED), projects.path());
    let brief = "A job is stuck.\nIts title says \"$(rm -rf ~)\" and `that` stays text.";

    let handoff = start_thread(&paths, "acme-demo/web", "CI · build", brief)
        .await
        .unwrap();

    let expected_dir = projects.path().join("acme/web");
    assert_eq!(
        handoff,
        T3Handoff::Started {
            thread_id: "thread-1".into(),
            project_dir: expected_dir.display().to_string(),
            thread_url: None,
        }
    );
    let expected_args = format!(
        "thread\nstart\n--json\n--title\nStuck job: CI · build\n{}\n-\n",
        expected_dir.display()
    );
    assert_eq!(started_args(bin.path()), expected_args);
    assert_eq!(
        std::fs::read_to_string(bin.path().join("t3-call.stdin")).unwrap(),
        brief
    );
}

#[tokio::test]
async fn a_repository_with_no_checkout_is_explained_and_t3_is_not_run() {
    let bin = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    checkout(&projects.path().join("web"), "git@github.com:other-org/web.git");
    let paths = paths(fake_t3(bin.path(), "exit 0"), projects.path());

    let error = start_thread(&paths, "acme-demo/web", "CI · build", "brief")
        .await
        .unwrap_err();

    assert!(matches!(error, T3Error::NoCheckout { .. }), "{error:?}");
    assert!(
        error
            .to_string()
            .starts_with("No GitHub checkout of acme-demo/web was found in "),
        "{error}"
    );
    assert!(
        !bin.path().join("t3-call.args").exists(),
        "t3 must not run without a project"
    );
    assert_eq!(find_checkout(projects.path(), "../web").await, None);
}

#[tokio::test]
async fn a_t3_failure_comes_back_with_its_message() {
    let bin = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    checkout(&projects.path().join("web"), "git@github.com:acme-demo/web.git");
    let paths = paths(
        fake_t3(
            bin.path(),
            "echo 'No running T3 Code server uses ~/.t3. Start T3 Code, then retry.' >&2; exit 1",
        ),
        projects.path(),
    );

    let error = start_thread(&paths, "acme-demo/web", "CI · build", "brief")
        .await
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "T3 Code couldn't start the thread. No running T3 Code server uses ~/.t3. Start T3 Code, then retry."
    );
}

#[tokio::test]
async fn a_reply_without_a_thread_id_or_in_time_is_unconfirmed_not_a_failure() {
    let bin = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    checkout(&projects.path().join("web"), "git@github.com:acme-demo/web.git");
    for (reply, says) in [
        ("echo started", "Check T3 Code before you send this job again"),
        ("sleep 5", "didn't answer within 0 seconds"),
    ] {
        let mut paths = paths(fake_t3(bin.path(), reply), projects.path());
        paths.start_timeout = Duration::from_millis(300);

        let handoff = start_thread(&paths, "acme-demo/web", "CI · build", "brief")
            .await
            .unwrap();

        assert!(
            matches!(&handoff, T3Handoff::Unconfirmed { message } if message.contains(says)),
            "{handoff:?}"
        );
    }
}

#[tokio::test]
async fn a_finding_goes_to_its_checkout_then_the_setting_then_the_inventorys_repos_then_scratch() {
    let bin = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let root = projects.path();
    let mut paths = paths(fake_t3(bin.path(), STARTED), root);
    paths.home = Some(home.path().to_path_buf());
    let dir = |p: &Path| p.display().to_string();
    let pick = |paths: &T3Paths, repo, setting, org| {
        let paths = paths.clone();
        async move { issue_project(&paths, repo, setting, org).await }
    };

    // Nothing to go on: no checkout, no setting, no inventory repository and no scratch folder.
    assert_eq!(pick(&paths, None, None, Some("acme")).await, Err(T3Error::NoProject));

    std::fs::create_dir_all(&paths.scratch).unwrap();
    assert_eq!(pick(&paths, None, None, None).await, Ok(dir(&paths.scratch)));

    checkout(&root.join("homelab"), "git@github.com:acme/homelab.git");
    assert_eq!(
        pick(&paths, None, None, Some("acme")).await,
        Ok(dir(&root.join("homelab")))
    );
    checkout(&root.join("tools/fleet"), "git@github.com:acme/fleet.git");
    assert_eq!(
        pick(&paths, None, None, Some("acme")).await,
        Ok(dir(&root.join("tools/fleet")))
    );

    std::fs::create_dir_all(home.path().join("work/ops")).unwrap();
    let setting = Some("~/work/ops");
    assert_eq!(
        pick(&paths, None, setting, Some("acme")).await,
        Ok(dir(&home.path().join("work/ops")))
    );
    assert_eq!(
        pick(&paths, None, Some(" proj-123 "), None).await,
        Ok("proj-123".into())
    );
    assert_eq!(
        pick(&paths, None, Some("~/missing"), Some("acme")).await,
        Err(T3Error::MissingProject("~/missing".into()))
    );
    // A blank setting counts as unset.
    assert_eq!(
        pick(&paths, None, Some("  "), Some("acme")).await,
        Ok(dir(&root.join("tools/fleet")))
    );

    checkout(&root.join("web"), "git@github.com:acme/web.git");
    assert_eq!(
        pick(&paths, Some("acme/web"), setting, Some("acme")).await,
        Ok(dir(&root.join("web")))
    );
    // A repository with no checkout falls through to the setting.
    assert_eq!(
        pick(&paths, Some("acme/api"), setting, Some("acme")).await,
        Ok(dir(&home.path().join("work/ops")))
    );

    let handoff = start_issue_thread(&paths, None, Some("proj-123"), None, "Offline", "brief")
        .await
        .unwrap();
    assert!(matches!(handoff, T3Handoff::Started { ref project_dir, .. } if project_dir == "proj-123"));
    assert_eq!(
        started_args(bin.path()),
        "thread\nstart\n--json\n--title\nFleet: Offline\nproj-123\n-\n"
    );
}

#[tokio::test]
async fn a_finding_with_no_project_is_explained_and_t3_is_not_run() {
    let bin = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let paths = paths(fake_t3(bin.path(), STARTED), projects.path());

    let error = start_issue_thread(&paths, Some("acme/web"), None, Some("acme"), "Offline", "brief")
        .await
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "Fleet found no T3 project for this item. Set a default T3 project in Settings, or copy the brief and start the thread yourself."
    );
    assert!(!bin.path().join("t3-call.args").exists());
}

#[tokio::test]
async fn the_thread_link_comes_from_t3_or_from_the_environment_id_and_only_a_t3_link_counts() {
    let bin = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(projects.path().join("missing-scratch")).unwrap();
    let shown = r#"echo '{"thread":{"threadId":"thread-1","link":"https://app.t3.codes/threads/env-a/thread-1"}}'"#;
    let foreign = r#"echo '{"thread":{"link":"https://example.com/threads/env-a/thread-1"}}'"#;
    let environment = |paths: &T3Paths| {
        let file = paths.t3_home.join("userdata/environment-id");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "env-b\n").unwrap();
    };
    for (show, with_environment, expected) in [
        (shown, false, Some("https://app.t3.codes/threads/env-a/thread-1")),
        (shown, true, Some("https://app.t3.codes/threads/env-a/thread-1")),
        ("exit 1", true, Some("https://app.t3.codes/threads/env-b/thread-1")),
        (foreign, true, Some("https://app.t3.codes/threads/env-b/thread-1")),
        (foreign, false, None),
        ("exit 1", false, None),
    ] {
        let projects = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(projects.path().join("missing-scratch")).unwrap();
        let paths = paths(fake(bin.path(), STARTED, show, "exit 0"), projects.path());
        if with_environment {
            environment(&paths);
        }

        let handoff = start_issue_thread(&paths, None, None, None, "Offline", "brief")
            .await
            .unwrap();

        let T3Handoff::Started { thread_url, .. } = handoff else {
            panic!("{handoff:?}")
        };
        assert_eq!(
            thread_url.as_deref(),
            expected,
            "show: {show}, environment: {with_environment}"
        );
    }
}

#[tokio::test]
async fn opening_a_thread_without_a_link_focuses_its_project_in_the_t3_app() {
    let bin = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let paths = paths(fake(bin.path(), STARTED, "exit 1", "exit 0"), projects.path());

    open_project(&paths, "/work/acme web").await.unwrap();

    assert_eq!(
        std::fs::read_to_string(bin.path().join("t3-app.args")).unwrap(),
        "app\n/work/acme web\n"
    );
    assert!(open_project(&paths, " ").await.is_err());
    assert!(open_project(&paths, "--help").await.is_err());
    assert!(
        issue_project(&paths, None, Some("--base-dir=/tmp"), None)
            .await
            .is_err()
    );
    let failing = self::paths(
        fake(
            bin.path(),
            STARTED,
            "exit 1",
            "echo 'T3 Code is not running.' >&2; exit 1",
        ),
        projects.path(),
    );
    assert_eq!(
        open_project(&failing, "/work").await.unwrap_err().to_string(),
        "T3 Code couldn't open the project. T3 Code is not running."
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Fleet opens only two-segment T3 Code thread links: `https://app.t3.codes/threads/<env>/<thread>`.
    #[test]
    fn only_plain_t3_thread_links_open(
        env in "[A-Za-z0-9_-]{1,20}",
        thread in "[A-Za-z0-9_-]{1,20}",
        other in "\\PC{0,60}",
    ) {
        let link = format!("https://app.t3.codes/threads/{env}/{thread}");
        prop_assert_eq!(thread_link(&link), Some(link.as_str()));
        let encoded_colon = format!("https://app.t3.codes/threads/{env}/mcp%3Alaunch%3A{thread}");
        prop_assert_eq!(thread_link(&encoded_colon), Some(encoded_colon.as_str()));
        prop_assert_eq!(thread_link("https://app.t3.codes/threads/%2e%2e/example"), None);
        prop_assert_eq!(thread_link("https://app.t3.codes/threads/%2E%2E/example"), None);
        prop_assert_eq!(thread_link("https://app.t3.codes/threads/env-a/%2fother"), None);
        prop_assert_eq!(thread_link("https://app.t3.codes/threads//thread-1"), None);
        prop_assert_eq!(thread_link("https://app.t3.codes/threads/env-a/"), None);
        prop_assert_eq!(thread_link("https://app.t3.codes/threads/env-a/thread-1/extra"), None);
        let ok_seg = |s: &str| {
            !s.is_empty()
                && s.split("%3A")
                    .flat_map(|p| p.split("%3a"))
                    .all(|p| p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
        };
        let mut parts = other.split('/');
        let valid_other = match (parts.next(), parts.next(), parts.next()) {
            (Some(a), Some(b), None) => ok_seg(a) && ok_seg(b),
            _ => false,
        };
        let candidate = format!("https://app.t3.codes/threads/{other}");
        prop_assert_eq!(thread_link(&candidate).is_some(), valid_other);
        if !other.starts_with("https://app.t3.codes/threads/") {
            prop_assert_eq!(thread_link(&other), None);
        }
    }
}
