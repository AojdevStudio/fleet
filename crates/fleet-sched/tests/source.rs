//! Source state against real Git repositories in temporary folders.
//!
//! - The snapshot leaves the submitter's index, branch and object store unchanged, and the
//!   worker's checkout has exactly the submitter's bytes.
//! - Each refusal names its path.
//! - Two names that differ only by case fail the round-trip check on a case-insensitive volume.

#![expect(clippy::unwrap_used, reason = "a test fails loudly on a broken fixture")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use fleet_sched::core::{AttemptId, Bytes, CommitHash, Fence, JobId, RepoUrl, SourceRef, TreeHash};
use fleet_sched::source::{BundleKind, CheckoutError, SnapshotError, checkout, remove_worktree, snapshot};

/// Runs Git with a fixed identity and no hooks or signing from the user's own config.
fn git(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(folder)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn write(path: &Path, content: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// A repository with one pushed commit on `main` and its bare remote.
fn repository(folder: &Path) -> PathBuf {
    std::fs::create_dir_all(folder).unwrap();
    let remote = folder.join("remote.git");
    git(
        folder,
        &["init", "-q", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    let work = folder.join("work");
    git(folder, &["init", "-q", "-b", "main", work.to_str().unwrap()]);
    write(&work.join("tracked.txt"), b"committed\n");
    write(&work.join(".gitignore"), b"ignored.txt\nbuild/\n");
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "first"]);
    // A relative remote, as `git remote add origin ../remote.git` makes it.
    git(&work, &["remote", "add", "origin", "../remote.git"]);
    git(&work, &["push", "-q", "origin", "main"]);
    work
}

/// Every file under a folder with its bytes.
fn files(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![folder.to_owned()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.insert(
                    path.strip_prefix(folder).unwrap().to_owned(),
                    std::fs::read(&path).unwrap(),
                );
            }
        }
    }
    found
}

#[test]
fn the_snapshot_leaves_the_repository_unchanged_and_round_trips_exact_bytes() {
    let folder = tempfile::tempdir().unwrap();
    let work = repository(folder.path());
    // A line-ending filter that would change bytes if Git applied it.
    write(&work.join(".gitattributes"), b"*.txt text=auto eol=lf\n");
    git(&work, &["add", ".gitattributes"]);
    git(&work, &["commit", "-q", "-m", "attributes"]);
    // A commit the remote does not have, so the bundle must carry it.
    write(&work.join("local.txt"), b"not pushed\n");
    write(&work.join("deleted.txt"), b"deleted on disk\n");
    git(&work, &["add", "local.txt", "deleted.txt"]);
    git(&work, &["commit", "-q", "-m", "local"]);
    std::fs::remove_file(work.join("deleted.txt")).unwrap();
    // A tracked file deleted on disk, a staged change, then an unstaged change on top, an
    // untracked file, a file with Windows line endings, and ignored files.
    write(&work.join("tracked.txt"), b"staged\n");
    git(&work, &["add", "tracked.txt"]);
    write(&work.join("tracked.txt"), b"on disk\n");
    write(&work.join("untracked.txt"), b"untracked\n");
    write(&work.join("windows.txt"), b"line\r\n");
    write(&work.join("ignored.txt"), b"secret\n");
    write(&work.join("build/output.bin"), b"build output\n");

    let git_dir = work.join(".git");
    let before = (
        files(&git_dir),
        git(&work, &["symbolic-ref", "HEAD"]),
        git(&work, &["rev-parse", "HEAD"]),
        git(&work, &["status", "--porcelain"]),
    );
    let snapshot = snapshot(&work, "origin", &[PathBuf::from("build/output.bin")], BundleKind::Thin).unwrap();
    let after = (
        files(&git_dir),
        git(&work, &["symbolic-ref", "HEAD"]),
        git(&work, &["rev-parse", "HEAD"]),
        git(&work, &["status", "--porcelain"]),
    );
    assert!(before == after, "the snapshot changed the repository");

    // One level deeper than the work folder, so a relative remote cannot resolve by chance.
    let caches = folder.path().join("worker").join("cache");
    let checkout_folder = folder.path().join("job");
    let source = SourceRef {
        repo: snapshot.remote.clone(),
        commit: snapshot.commit.clone(),
        tree: snapshot.tree.clone(),
        bundle: Bytes(snapshot.bundle_size),
    };
    let attempt = AttemptId {
        job: JobId(1),
        fence: Fence(1),
    };
    checkout(&caches, &source, &snapshot.bundle, &checkout_folder, attempt).unwrap();
    let mut expected = files(&work);
    expected.retain(|path, _| {
        !path.starts_with(".git") || path == Path::new(".gitattributes") || path == Path::new(".gitignore")
    });
    expected.remove(Path::new("ignored.txt"));
    let mut received = files(&checkout_folder);
    received.remove(Path::new(".git"));
    assert_eq!(received, expected);
}

#[test]
fn a_complete_bundle_carries_what_a_thin_one_leaves_out() {
    let folder = tempfile::tempdir().unwrap();
    let work = repository(folder.path());
    write(&work.join("tracked.txt"), b"changed\n");
    let source = |snapshot: &fleet_sched::source::Snapshot| SourceRef {
        repo: RepoUrl(folder.path().join("no-such-remote").display().to_string()),
        commit: snapshot.commit.clone(),
        tree: snapshot.tree.clone(),
        bundle: Bytes(snapshot.bundle_size),
    };
    let attempt = AttemptId {
        job: JobId(2),
        fence: Fence(1),
    };
    // The worker cannot reach a remote, so the thin bundle's base is missing.
    let thin = snapshot(&work, "origin", &[], BundleKind::Thin).unwrap();
    let error = checkout(
        &folder.path().join("cache"),
        &source(&thin),
        &thin.bundle,
        &folder.path().join("a"),
        attempt,
    )
    .unwrap_err();
    assert!(matches!(error, CheckoutError::Unavailable(_)), "{error}");
    let complete = snapshot(&work, "origin", &[], BundleKind::Complete).unwrap();
    checkout(
        &folder.path().join("cache"),
        &source(&complete),
        &complete.bundle,
        &folder.path().join("b"),
        attempt,
    )
    .unwrap();
}

#[test]
fn each_refusal_names_its_path() {
    let folder = tempfile::tempdir().unwrap();
    let refusal = |work: &Path| snapshot(work, "origin", &[], BundleKind::Thin).unwrap_err().to_string();

    // A nested repository that is not a submodule.
    let work = repository(&folder.path().join("nested"));
    git(&work, &["init", "-q", "inner/repo"]);
    write(&work.join("inner/repo/file.txt"), b"x\n");
    let message = refusal(&work);
    assert!(
        message.starts_with("inner/repo is a Git repository inside this one."),
        "{message}"
    );

    // A submodule with uncommitted changes, then with a commit its remote lacks.
    let base = folder.path().join("submodule");
    let child_remote = base.join("child.git");
    std::fs::create_dir_all(&base).unwrap();
    git(
        &base,
        &["init", "-q", "--bare", "-b", "main", child_remote.to_str().unwrap()],
    );
    let seed = base.join("seed");
    git(&base, &["init", "-q", "-b", "main", seed.to_str().unwrap()]);
    write(&seed.join("lib.txt"), b"v1\n");
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-q", "-m", "v1"]);
    git(&seed, &["push", "-q", child_remote.to_str().unwrap(), "main"]);
    let work = repository(&base);
    git(
        &work,
        &["submodule", "add", "-q", child_remote.to_str().unwrap(), "vendor/child"],
    );
    git(&work, &["commit", "-q", "-m", "submodule"]);
    assert!(
        snapshot(&work, "origin", &[], BundleKind::Thin).is_ok(),
        "a clean, pushed submodule is fine"
    );
    write(&work.join("vendor/child/lib.txt"), b"v2\n");
    let message = refusal(&work);
    assert!(
        message.starts_with("The submodule vendor/child has uncommitted changes."),
        "{message}"
    );
    git(&work.join("vendor/child"), &["commit", "-q", "-am", "v2"]);
    let message = refusal(&work);
    assert!(
        message.starts_with("The submodule vendor/child has commits that are not on its remote."),
        "{message}"
    );

    // An included path that does not exist, in an otherwise clean repository.
    let work = repository(&folder.path().join("include"));
    let error = snapshot(&work, "origin", &[PathBuf::from("missing.bin")], BundleKind::Thin).unwrap_err();
    assert!(
        matches!(&error, SnapshotError::MissingInclude(path) if path == Path::new("missing.bin")),
        "{error}"
    );
}

#[test]
fn names_that_differ_only_by_case_fail_the_round_trip_check() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("Probe"), b"").unwrap();
    if !folder.path().join("probe").exists() {
        eprintln!(
            "skipped: {} is on a case-sensitive volume, where two names that differ only by case are two files",
            folder.path().display()
        );
        return;
    }
    // Build the tree with Git's plumbing, as a Linux machine would have committed it.
    let source = folder.path().join("source.git");
    git(folder.path(), &["init", "-q", "--bare", source.to_str().unwrap()]);
    let blob = |content: &str| {
        let file = folder.path().join("blob");
        std::fs::write(&file, content).unwrap();
        git(&source, &["hash-object", "-w", file.to_str().unwrap()])
    };
    let (upper, lower) = (blob("uppercase\n"), blob("lowercase\n"));
    let index = folder.path().join("index");
    let with_index = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&source)
            .env("GIT_INDEX_FILE", &index)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    with_index(&["update-index", "--add", "--cacheinfo", &format!("100644,{upper},Input")]);
    with_index(&["update-index", "--add", "--cacheinfo", &format!("100644,{lower},input")]);
    let tree = with_index(&["write-tree"]);
    let commit = git(
        &source,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@e.invalid",
            "commit-tree",
            &tree,
            "-m",
            "case",
        ],
    );
    git(&source, &["update-ref", "refs/fleet/snapshot", &commit]);
    let bundle = folder.path().join("case.bundle");
    git(
        &source,
        &[
            "bundle",
            "create",
            "-q",
            bundle.to_str().unwrap(),
            "refs/fleet/snapshot",
        ],
    );

    let error = checkout(
        &folder.path().join("cache"),
        &SourceRef {
            repo: RepoUrl(source.display().to_string()),
            commit: CommitHash(commit),
            tree: TreeHash(tree),
            bundle: Bytes(0),
        },
        &bundle,
        &folder.path().join("job"),
        AttemptId {
            job: JobId(3),
            fence: Fence(1),
        },
    )
    .unwrap_err();
    let CheckoutError::Mismatch(paths) = error else {
        panic!("expected a mismatch, got {error}");
    };
    assert!(
        paths
            .iter()
            .any(|line| line.starts_with("Input ") || line.starts_with("input ")),
        "{paths:?}"
    );
}

/// The job's source for a snapshot, with the remote the snapshot found.
fn source_of(snapshot: &fleet_sched::source::Snapshot) -> SourceRef {
    SourceRef {
        repo: snapshot.remote.clone(),
        commit: snapshot.commit.clone(),
        tree: snapshot.tree.clone(),
        bundle: Bytes(snapshot.bundle_size),
    }
}

#[test]
fn an_address_that_starts_with_a_dash_never_reaches_git_as_an_option() {
    let folder = tempfile::tempdir().unwrap();
    let work = repository(folder.path());
    let snapshot = snapshot(&work, "origin", &[], BundleKind::Complete).unwrap();
    let marker = folder.path().join("injected");

    // The worker side: a job's address is a Git option that runs a command.
    let mut source = source_of(&snapshot);
    source.repo = RepoUrl(format!("--upload-pack=touch {}", marker.display()));
    let attempt = AttemptId {
        job: JobId(4),
        fence: Fence(1),
    };
    let result = checkout(
        &folder.path().join("cache"),
        &source,
        &snapshot.bundle,
        &folder.path().join("job"),
        attempt,
    );
    assert!(!marker.exists(), "git ran the address as an option");
    let message = result.unwrap_err().to_string();
    assert!(
        message.starts_with("The repository address --upload-pack="),
        "{message}"
    );

    // The submitter side: the remote's own address is such an option.
    git(
        &work,
        &[
            "config",
            "remote.origin.url",
            &format!("--upload-pack=touch {}", marker.display()),
        ],
    );
    let message = fleet_sched::source::snapshot(&work, "origin", &[], BundleKind::Thin)
        .unwrap_err()
        .to_string();
    assert!(
        message.starts_with("The repository address --upload-pack="),
        "{message}"
    );
    assert!(!marker.exists(), "git ran the address as an option");
}

#[test]
fn a_submit_from_a_git_hook_leaves_the_repository_unchanged() {
    const NAME: &str = "a_submit_from_a_git_hook_leaves_the_repository_unchanged";
    // The child copy of this test: it takes the snapshot inside the hook's environment.
    if let Some(work) = std::env::var_os("FLEET_TEST_SNAPSHOT_IN_HOOK") {
        snapshot(Path::new(&work), "origin", &[], BundleKind::Thin).unwrap();
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let work = repository(folder.path());
    write(&work.join("tracked.txt"), b"unstaged\n");
    write(&work.join("untracked.txt"), b"untracked\n");
    let git_dir = work.join(".git");
    let before = (files(&git_dir), git(&work, &["status", "--porcelain"]));
    // A pre-commit or pre-push hook runs with these set to the real repository.
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env("FLEET_TEST_SNAPSHOT_IN_HOOK", &work)
        .env("GIT_DIR", &git_dir)
        .env("GIT_INDEX_FILE", git_dir.join("index"))
        .env("GIT_OBJECT_DIRECTORY", git_dir.join("objects"))
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "the snapshot failed inside the hook:\n{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let after = (files(&git_dir), git(&work, &["status", "--porcelain"]));
    assert!(
        before == after,
        "the snapshot changed the repository: {:?} became {:?}",
        before.1,
        after.1
    );
}

#[test]
fn a_tracked_file_under_a_content_filter_arrives_with_its_bytes_on_disk() {
    let folder = tempfile::tempdir().unwrap();
    let work = repository(folder.path());
    // Git stores this file with LF and keeps CRLF on disk.
    write(&work.join(".gitattributes"), b"*.txt text eol=crlf\n");
    write(&work.join("crlf.txt"), b"hello\r\nworld\r\n");
    // An older modification time than the index, so Git trusts its stat cache for the file.
    std::fs::File::options()
        .write(true)
        .open(work.join("crlf.txt"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60))
        .unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "filtered"]);
    git(&work, &["push", "-q", "origin", "main"]);

    let snapshot = snapshot(&work, "origin", &[], BundleKind::Thin).unwrap();
    let job = folder.path().join("job");
    let attempt = AttemptId {
        job: JobId(5),
        fence: Fence(1),
    };
    checkout(
        &folder.path().join("worker").join("cache"),
        &source_of(&snapshot),
        &snapshot.bundle,
        &job,
        attempt,
    )
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&std::fs::read(job.join("crlf.txt")).unwrap()),
        "hello\r\nworld\r\n"
    );
}

#[test]
fn a_commit_whose_tree_is_not_the_jobs_tree_is_a_source_mismatch() {
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("source.git");
    git(folder.path(), &["init", "-q", "--bare", source.to_str().unwrap()]);
    // Builds a tree from `mode,id,path` entries with a fresh index.
    let tree_of = |name: &str, entries: &[String]| {
        let index = folder.path().join(name);
        for entry in entries {
            let output = Command::new("git")
                .current_dir(&source)
                .env("GIT_INDEX_FILE", &index)
                .args(["update-index", "--add", "--cacheinfo", entry])
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
        let output = Command::new("git")
            .current_dir(&source)
            .env("GIT_INDEX_FILE", &index)
            .arg("write-tree")
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let file = folder.path().join("evil.txt");
    std::fs::write(&file, b"not in the job's tree\n").unwrap();
    let blob = git(&source, &["hash-object", "-w", file.to_str().unwrap()]);
    // The job's tree has a submodule at `sub`. The commit has a plain file there instead.
    let named = tree_of("named", &[format!("160000,{},sub", "1".repeat(40))]);
    let actual = tree_of("actual", &[format!("100644,{blob},sub/evil.txt")]);
    let commit_tree = |tree: &str, parent: Option<&str>| {
        let mut args = vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@e.invalid",
            "commit-tree",
            tree,
        ];
        if let Some(parent) = parent {
            args.extend(["-p", parent]);
        }
        args.extend(["-m", "tree"]);
        git(&source, &args)
    };
    // The parent carries the job's tree, so the worker's cache has it.
    let parent = commit_tree(&named, None);
    let commit = commit_tree(&actual, Some(&parent));
    git(&source, &["update-ref", "refs/fleet/snapshot", &commit]);
    let bundle = folder.path().join("tree.bundle");
    git(
        &source,
        &[
            "bundle",
            "create",
            "-q",
            bundle.to_str().unwrap(),
            "refs/fleet/snapshot",
        ],
    );

    let job = folder.path().join("job");
    let error = checkout(
        &folder.path().join("cache"),
        &SourceRef {
            repo: RepoUrl(source.display().to_string()),
            commit: CommitHash(commit),
            tree: TreeHash(named),
            bundle: Bytes(0),
        },
        &bundle,
        &job,
        AttemptId {
            job: JobId(6),
            fence: Fence(1),
        },
    )
    .unwrap_err();
    assert!(matches!(error, CheckoutError::Mismatch(_)), "{error}");
}

#[test]
fn a_git_lfs_change_the_remote_lacks_is_refused_when_staged_or_committed() {
    let folder = tempfile::tempdir().unwrap();
    let work = repository(folder.path());
    // Git LFS itself is not needed: the attribute is what counts.
    write(
        &work.join(".gitattributes"),
        b"*.bin filter=lfs diff=lfs merge=lfs -text\n",
    );
    write(
        &work.join("assets/model.bin"),
        b"version https://git-lfs.github.com/spec/v1\noid sha256:0000000000000000000000000000000000000000000000000000000000000000\nsize 4\n",
    );
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "lfs"]);
    git(&work, &["push", "-q", "origin", "main"]);
    // A later commit the remote lacks, which does not touch the Git LFS file.
    write(&work.join("notes.txt"), b"local\n");
    git(&work, &["add", "notes.txt"]);
    git(&work, &["commit", "-q", "-m", "local"]);
    assert!(
        snapshot(&work, "origin", &[], BundleKind::Thin).is_ok(),
        "a pointer the remote has is fine"
    );
    let refusal = || {
        snapshot(&work, "origin", &[], BundleKind::Thin)
            .unwrap_err()
            .to_string()
    };

    write(&work.join("assets/model.bin"), b"real content\n");
    let message = refusal();
    assert!(
        message.starts_with("assets/model.bin is a Git LFS file with changes."),
        "changed on disk: {message}"
    );
    git(&work, &["add", "assets/model.bin"]);
    let message = refusal();
    assert!(
        message.starts_with("assets/model.bin is a Git LFS file with changes."),
        "staged: {message}"
    );
    git(&work, &["commit", "-q", "-m", "not pushed"]);
    let message = refusal();
    assert!(
        message.starts_with("assets/model.bin is a Git LFS file with changes."),
        "committed: {message}"
    );
}

/// A checkout that never got as far as a cache has nothing to remove. A cache that Git cannot use
/// is an error, because a worktree of it may be left.
#[test]
fn removing_a_worktree_fails_only_when_one_may_be_left() {
    let folder = tempfile::tempdir().unwrap();
    let work = repository(folder.path());
    let snapshot = snapshot(&work, "origin", &[], BundleKind::Complete).unwrap();
    let source = SourceRef {
        repo: snapshot.remote.clone(),
        commit: snapshot.commit.clone(),
        tree: snapshot.tree.clone(),
        bundle: Bytes(snapshot.bundle_size),
    };
    let caches = folder.path().join("cache");
    let job = folder.path().join("job");
    let attempt = AttemptId {
        job: JobId(1),
        fence: Fence(1),
    };
    remove_worktree(&caches, &source, &job, attempt).unwrap();
    assert!(!caches.exists());

    std::fs::create_dir_all(&caches).unwrap();
    checkout(&caches, &source, &snapshot.bundle, &job, attempt).unwrap();
    remove_worktree(&caches, &source, &job, attempt).unwrap();
    assert!(!job.exists());

    checkout(&caches, &source, &snapshot.bundle, &job, attempt).unwrap();
    let cache = std::fs::read_dir(&caches).unwrap().next().unwrap().unwrap().path();
    std::fs::remove_file(cache.join("HEAD")).unwrap();
    remove_worktree(&caches, &source, &job, attempt).unwrap_err();
}
