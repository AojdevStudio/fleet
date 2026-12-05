//! Sending a stuck job to T3 Code through a *fake* `t3` (never the real CLI or a
//! real thread): the project is the checkout whose `origin` is the job's
//! repository, the brief goes on stdin, and failures come back as sentences.

#![expect(clippy::unwrap_used, reason = "test fixtures fail the test loudly")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use fleet::t3::{T3Error, T3Handoff, T3Paths, find_checkout, start_thread};

/// A fake `t3` that saves its arguments and stdin next to itself, then runs `reply`.
fn fake_t3(dir: &Path, reply: &str) -> PathBuf {
    let path = dir.join("t3");
    let log = dir.join("t3-call");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{args}'\ncat > '{stdin}'\n{reply}\n",
            args = log.with_extension("args").display(),
            stdin = log.with_extension("stdin").display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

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
    let paths = T3Paths {
        t3: fake_t3(
            bin.path(),
            r#"echo '{"threadId":"thread-1","projectId":"p1","runId":"r1"}'"#,
        ),
        projects: projects.path().to_path_buf(),
    };
    let brief = "A job is stuck.\nIts title says \"$(rm -rf ~)\" and `that` stays text.";

    let handoff = start_thread(&paths, "acme-demo/web", "CI · build", brief)
        .await
        .unwrap();

    let expected_dir = projects.path().join("acme/web");
    assert_eq!(
        handoff,
        T3Handoff::Started {
            thread_id: "thread-1".into(),
            project_dir: expected_dir.display().to_string()
        }
    );
    let args = std::fs::read_to_string(bin.path().join("t3-call.args")).unwrap();
    let expected_args = format!(
        "thread\nstart\n--json\n--title\nStuck job: CI · build\n{}\n-\n",
        expected_dir.display()
    );
    assert_eq!(args, expected_args);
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
    let paths = T3Paths {
        t3: fake_t3(bin.path(), "exit 0"),
        projects: projects.path().to_path_buf(),
    };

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
    let paths = T3Paths {
        t3: fake_t3(
            bin.path(),
            "echo 'No running T3 Code server uses ~/.t3. Start T3 Code, then retry.' >&2; exit 1",
        ),
        projects: projects.path().to_path_buf(),
    };

    let error = start_thread(&paths, "acme-demo/web", "CI · build", "brief")
        .await
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "T3 Code couldn't start the thread. No running T3 Code server uses ~/.t3. Start T3 Code, then retry."
    );
}

#[tokio::test]
async fn a_reply_without_a_thread_id_is_unconfirmed_not_a_failure() {
    let bin = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    checkout(&projects.path().join("web"), "git@github.com:acme-demo/web.git");
    let paths = T3Paths {
        t3: fake_t3(bin.path(), "echo started"),
        projects: projects.path().to_path_buf(),
    };

    let handoff = start_thread(&paths, "acme-demo/web", "CI · build", "brief")
        .await
        .unwrap();

    assert!(
        matches!(&handoff, T3Handoff::Unconfirmed { message } if message.contains("Check T3 Code before you send this job again")),
        "{handoff:?}"
    );
}
