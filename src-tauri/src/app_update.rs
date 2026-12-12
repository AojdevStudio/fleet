//! Keeps the app on GitHub's `main`. `scripts/install-app.sh` builds the app with its commit and
//! GitHub URL. The check compares that commit with `main`. The update resets the app's own source
//! copy to `main`, builds it there with that revision's installer, replaces the running bundle and
//! opens it again. The user's own checkouts are never read or changed.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use fleet::engine::desired::ChangeLock;
use serde::Serialize;
use tokio::process::Command;

/// The full commit this build came from, with `-dirty` for uncommitted changes.
/// Unset in builds that didn't come from `install-app.sh`.
const BUILD_COMMIT: Option<&str> = option_env!("RUNNER_DASHBOARD_COMMIT");
/// The HTTPS URL of the repository the build came from.
const BUILD_REPO: Option<&str> = option_env!("RUNNER_DASHBOARD_REPO");
const UPDATE_SCRIPT: &str = include_str!("app_update.sh");
const APP_BUNDLE: &str = "Runner Dashboard.app";
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum AppUpdate {
    /// Built without `install-app.sh`, so there is nothing to compare.
    Development,
    UpToDate {
        current: String,
    },
    Available {
        current: String,
        latest: String,
    },
    CheckFailed {
        current: String,
        error: String,
    },
}

/// What an installed build knows about where it came from.
struct Build {
    commit: &'static str,
    repo: &'static str,
}

fn build() -> Option<Build> {
    Some(Build {
        commit: BUILD_COMMIT?,
        repo: BUILD_REPO?,
    })
}

/// GUI apps get a minimal PATH, so the build tools' usual homes go first.
fn tool_path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let current = std::env::var("PATH").unwrap_or_default();
    format!("/opt/homebrew/bin:/usr/local/bin:{home}/.cargo/bin:{home}/Library/pnpm:{home}/.local/bin:{current}")
}

fn git() -> Command {
    let mut command = Command::new("git");
    command
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

pub async fn check() -> AppUpdate {
    let Some(build) = build() else {
        return AppUpdate::Development;
    };
    let current = build.commit.to_string();
    let update = match latest_main(build.repo).await {
        Ok(latest) => compare(current, latest),
        Err(error) => AppUpdate::CheckFailed { current, error },
    };
    tracing::info!(?update, "checked for an app update");
    update
}

fn compare(current: String, latest: String) -> AppUpdate {
    if current == latest {
        AppUpdate::UpToDate { current }
    } else {
        AppUpdate::Available { current, latest }
    }
}

async fn latest_main(repo: &str) -> Result<String, String> {
    let mut command = git();
    command.args(["ls-remote", repo, "refs/heads/main"]);
    let out = tokio::time::timeout(CHECK_TIMEOUT, command.output())
        .await
        .map_err(|_| "GitHub didn't answer within 20 seconds.".to_string())?
        .map_err(|e| format!("Couldn't run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "Couldn't read main from {repo}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .map(str::to_string)
        .ok_or_else(|| format!("{repo} has no main branch."))
}

/// The folder that holds the running bundle, so the update replaces this copy and no other.
fn install_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Couldn't find the running app: {e}"))?;
    let bundle = exe
        .ancestors()
        .nth(3)
        .ok_or("The running app isn't inside an app bundle.")?;
    if bundle.file_name().and_then(|n| n.to_str()) != Some(APP_BUNDLE) {
        return Err(format!(
            "Update replaces {APP_BUNDLE}, but this copy runs from {}.",
            bundle.display()
        ));
    }
    bundle
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "The running app has no parent folder.".into())
}

/// Builds `main` and installs it over the running bundle. On success the installer quits this
/// app and opens the new one, so this returns only when the update failed before the app quit.
/// The update and every process it starts hold `lock`, so no fleet change or second update can
/// start in any copy of the app until the installer is done.
pub async fn install(lock: ChangeLock, cache_dir: PathBuf, log_dir: PathBuf) -> Result<(), String> {
    let build = build().ok_or("This build didn't come from install-app.sh, so it can't update itself.")?;
    let install_dir = install_dir()?;
    std::fs::create_dir_all(&log_dir).map_err(|e| format!("Couldn't create {}: {e}", log_dir.display()))?;
    let log_path = log_dir.join("update.log");
    let log = std::fs::File::create(&log_path).map_err(|e| format!("Couldn't create {}: {e}", log_path.display()))?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;
    let status = Command::new("/bin/sh")
        .args(["-c", UPDATE_SCRIPT])
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("SOURCE", cache_dir.join("source"))
        .env("REPO", build.repo)
        .env("RUNNER_DASHBOARD_REPO", build.repo)
        .env("INSTALL_DIR", &install_dir)
        .env("RELAUNCH", "1")
        // The lock as stdin, so the update and its children share it. Nothing reads it.
        .stdin(
            lock.share()
                .map_err(|e| format!("Couldn't share the change lock: {e}"))?,
        )
        .stdout(log)
        .stderr(log_err)
        // Its own process group, so the installer outlives this app when it quits it.
        .process_group(0)
        .status()
        .await
        .map_err(|e| format!("Couldn't start the update: {e}"))?;
    if status.success() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&log_path).unwrap_or_default();
    let mut tail: Vec<&str> = text.lines().rev().take(4).collect();
    tail.reverse();
    Err(format!(
        "The update failed. The full log is {}.\n{}",
        log_path.display(),
        tail.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use proptest::prelude::*;

    use super::*;

    const MAIN: &str = "ad93dbb0d054c074089e1664f52afa9a7096eae5";

    /// `install-app.sh`'s `github_url`, run by `sh` with a fake `ssh -G` on `PATH`. The fake resolves
    /// `github.com-*` and `gh-*` to GitHub, `review-gh` to GitHub except for user `git`, fails for
    /// `broken-gh` after printing GitHub, and resolves any other name to itself.
    #[cfg(unix)]
    fn github_url(remote: &str) -> String {
        github_url_with(remote, &[])
    }

    /// `github_url` with extra environment, such as git config set through `GIT_CONFIG_*`.
    #[cfg(unix)]
    fn github_url_with(remote: &str, env: &[(&str, &str)]) -> String {
        use std::os::unix::fs::PermissionsExt;

        let script = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/install-app.sh"))
            .expect("read install-app.sh");
        let start = script.find("github_url() {").expect("github_url is defined");
        let end = start + script[start..].find("\n}\n").expect("github_url ends") + 3;
        let dir = tempfile::tempdir().expect("tempdir");
        let ssh = dir.path().join("ssh");
        std::fs::write(
            &ssh,
            concat!(
                "#!/bin/sh\n",
                // Like ssh, -G may come anywhere before the host, after options such as -o.
                "config=\"\"; user=\"\"; named=\"\"\n",
                "while [ $# -gt 1 ]; do case \"$1\" in\n",
                "  -G) config=1; shift ;;\n",
                "  -l) user=$2; shift 2 ;;\n",
                "  -p) shift 2 ;;\n",
                "  -o) case \"$2\" in HostName=*) named=${2#HostName=} ;; esac; shift 2 ;;\n",
                "  *) shift ;;\n",
                "esac; done\n",
                "[ -n \"$config\" ] || exit 2\n",
                "[ -z \"$named\" ] || { echo \"hostname $named\"; exit 0; }\n",
                "case \"$1:$user\" in\n",
                "  review-gh:git) echo \"hostname mirror.example\" ;;\n",
                "  review-gh:*|github.com-*|gh-*) echo \"hostname github.com\" ;;\n",
                "  broken-gh:*) echo \"hostname github.com\"; exit 255 ;;\n",
                "  *) echo \"hostname $1\" ;;\n",
                "esac\n",
            ),
        )
        .expect("write fake ssh");
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod fake ssh");
        let path = format!("{}:{}", dir.path().display(), std::env::var("PATH").unwrap_or_default());
        let out = std::process::Command::new("sh")
            .arg("-c")
            // The script runs under `set -eu` and calls github_url in an assignment, so a step that
            // fails there stops the install. The helper runs it the same way.
            .arg(format!(
                "set -eu\n{}\nurl=\"$(github_url \"$1\")\"\nprintf '%s\\n' \"$url\"",
                &script[start..end]
            ))
            .arg("sh")
            .arg(remote)
            .env("PATH", path)
            // Outside any repository, so no checkout's own git config decides the result.
            .current_dir(dir.path())
            .env_remove("GIT_SSH_COMMAND")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .envs(env.iter().copied())
            .output()
            .expect("run github_url");
        assert!(
            out.status.success(),
            "github_url stopped the install for {remote:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("utf-8").trim().to_string()
    }

    #[cfg(unix)]
    proptest! {
        /// Every remote form that names a github.com repository gives its public HTTPS URL.
        #[test]
        fn every_github_remote_form_gives_the_public_url(
            owner in "[A-Za-z0-9][A-Za-z0-9-]{0,15}",
            repo in "[A-Za-z0-9_][A-Za-z0-9_.-]{0,15}".prop_filter("a repo name never ends in .git", |r| !r.ends_with(".git") && !r.ends_with('.')),
            git in proptest::bool::ANY,
            form in 0usize..9,
        ) {
            let suffix = if git { ".git" } else { "" };
            let remote = match form {
                0 => format!("https://github.com/{owner}/{repo}{suffix}"),
                1 => format!("https://github.com/{owner}/{repo}/"),
                2 => format!("https://{owner}@github.com/{owner}/{repo}{suffix}"),
                3 => format!("git@github.com:{owner}/{repo}{suffix}"),
                4 => format!("ssh://git@github.com/{owner}/{repo}{suffix}"),
                5 => format!("git@github.com-work:{owner}/{repo}{suffix}"),
                6 => format!("git@gh-{owner}:{owner}/{repo}{suffix}"),
                7 => format!("ssh://git@github.com-work/{owner}/{repo}{suffix}"),
                _ => format!("ssh://git@ssh.github.com:443/{owner}/{repo}{suffix}"),
            };
            prop_assert_eq!(github_url(&remote), format!("https://github.com/{owner}/{repo}"), "remote {}", remote);
        }

        /// A remote on any other host, or an alias that resolves to one, gives no URL.
        #[test]
        fn other_hosts_give_no_url(
            owner in "[A-Za-z0-9][A-Za-z0-9-]{0,15}",
            repo in "[A-Za-z0-9_][A-Za-z0-9_.-]{0,15}",
            host in proptest::sample::select(vec!["gitlab.com", "example.org", "github.com.example.org", "gitlab-work"]),
            form in 0usize..3,
        ) {
            let remote = match form {
                0 => format!("https://{host}/{owner}/{repo}"),
                1 => format!("git@{host}:{owner}/{repo}.git"),
                _ => format!("ssh://git@{host}/{owner}/{repo}.git"),
            };
            prop_assert_eq!(github_url(&remote), "", "remote {}", remote);
        }
    }

    /// Remotes that once gave a GitHub URL they don't name: GitHub in another transport's path,
    /// a newline, a `..` path, ssh.github.com over https, a port that isn't a number, an alias that
    /// is GitHub only for another user, and an `ssh -G` that failed.
    #[cfg(unix)]
    #[test]
    fn remotes_that_only_look_like_github_give_no_url() {
        for remote in [
            "git://mirror.example/team/user@github.com:owner/repo",
            "/some/path/user@github.com:owner/repo",
            "https://github.com/owner/bad dir\nother/repo",
            "https://github.com/owner/..",
            "https://github.com/../repo",
            "https://ssh.github.com/owner/repo",
            "https://github.com:notaport/owner/repo",
            "git@review-gh:owner/repo",
            "git@broken-gh:owner/repo",
            "https://github.com:65536/owner/repo.git",
            "https://fake-user@other.example@github.com/owner/repo.git",
        ] {
            assert_eq!(github_url(remote), "", "remote {remote:?}");
        }
    }

    /// Git reaches an SSH remote through its own SSH command, so the host that command names counts.
    #[cfg(unix)]
    #[test]
    fn git_ssh_command_decides_the_ssh_host() {
        let elsewhere = "ssh -o HostName=mirror.example";
        for env in [
            vec![("GIT_SSH_COMMAND", elsewhere)],
            vec![
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", "core.sshCommand"),
                ("GIT_CONFIG_VALUE_0", elsewhere),
            ],
        ] {
            assert_eq!(
                github_url_with("git@github.com:owner/repo.git", &env),
                "",
                "env {env:?}"
            );
        }
        assert_eq!(
            github_url_with(
                "git@github.com:owner/repo.git",
                &[("GIT_SSH_COMMAND", "ssh -o HostName=github.com")]
            ),
            "https://github.com/owner/repo"
        );
        // Host names are not case sensitive.
        assert_eq!(
            github_url("https://GitHub.COM/owner/repo.git"),
            "https://github.com/owner/repo"
        );
    }

    #[test]
    fn the_same_commit_is_up_to_date() {
        assert_eq!(
            compare(MAIN.into(), MAIN.into()),
            AppUpdate::UpToDate { current: MAIN.into() }
        );
    }

    #[test]
    fn another_commit_or_local_edits_need_an_update() {
        for current in ["1169379aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &format!("{MAIN}-dirty")] {
            assert_eq!(
                compare(current.into(), MAIN.into()),
                AppUpdate::Available {
                    current: current.into(),
                    latest: MAIN.into()
                }
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn install_script_serializes_with_change_lock_across_terminal_and_in_app_runs() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::fs::PermissionsExt;

        let script_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/install-app.sh");
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let change_lock = home.join("Library/Application Support/dev.runnerdashboard.app/change.lock");
        std::fs::create_dir_all(change_lock.parent().expect("lock parent")).expect("create lock dir");
        let dir_a = dir.path().join("AppsA");
        let dir_b = dir.path().join("AppsB");
        let fake_bin = dir.path().join("bin");
        std::fs::create_dir_all(&dir_a).expect("create dir_a");
        std::fs::create_dir_all(&dir_b).expect("create dir_b");
        std::fs::create_dir_all(&fake_bin).expect("create bin");

        // Fake `pnpm` that prints LOCKS_ACQUIRED and exits 42 (or sleeps / spawns a bg helper
        // depending on FAKE_PNPM_MODE) so we exercise the real `scripts/install-app.sh` end-to-end
        // without running a real build.
        let fake_pnpm = fake_bin.join("pnpm");
        std::fs::write(
            &fake_pnpm,
            r#"#!/bin/sh
echo "LOCKS_ACQUIRED"
case "${FAKE_PNPM_MODE:-fail}" in
  hold)
    sleep 1.0
    exit 42
    ;;
  spawn-helper)
    sleep 10 </dev/null >/dev/null 2>&1 &
    printf '%s' "$!" > "$HELPER_PID_FILE"
    exit 42
    ;;
  *)
    exit 42
    ;;
esac
"#,
        )
        .expect("write fake pnpm");
        std::fs::set_permissions(&fake_pnpm, std::fs::Permissions::from_mode(0o755)).expect("chmod fake pnpm");
        let path_env = format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap_or_default());

        let held = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&change_lock)
            .expect("open change.lock");
        held.try_lock().expect("lock change.lock");

        // 1. Terminal install is refused while canonical change.lock is held, even if an
        // ambient CHANGE_LOCK env var points somewhere else.
        let bogus_lock = dir.path().join("other.lock");
        let out = std::process::Command::new("/bin/sh")
            .arg(&script_path)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dir_a)
            .env("CHANGE_LOCK", &bogus_lock)
            .env("PATH", &path_env)
            .stdin(Stdio::null())
            .output()
            .expect("run install-app.sh");
        assert!(
            !out.status.success(),
            "Terminal install must fail while canonical change.lock is held"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("another fleet change or install"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !String::from_utf8_lossy(&out.stdout).contains("LOCKS_ACQUIRED"),
            "must fail before reaching build step"
        );

        // 2. Spoofed `< change.lock` from Terminal is also refused while another process holds it.
        let spoof = std::fs::File::open(&change_lock).expect("open spoof");
        let out = std::process::Command::new("/bin/sh")
            .arg(&script_path)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dir_a)
            .env("PATH", &path_env)
            .stdin(spoof)
            .output()
            .expect("run spoofed install-app.sh");
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("another fleet change or install"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        // 3. In-app updater passing the held canonical change.lock on stdin passes both locks
        // and reaches the build step.
        let inherited = held.try_clone().expect("clone lock");
        let out = std::process::Command::new("/bin/sh")
            .arg(&script_path)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dir_a)
            .env("PATH", &path_env)
            .stdin(inherited)
            .output()
            .expect("run in-app install-app.sh");
        assert_eq!(
            out.status.code(),
            Some(42),
            "expected fake pnpm exit 42 after locks passed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "LOCKS_ACQUIRED");

        drop(held);

        // 4. Two Terminal installs targeting DIFFERENT folders still serialize on change.lock.
        let mut first = std::process::Command::new("/bin/sh")
            .arg(&script_path)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dir_a)
            .env("PATH", &path_env)
            .env("FAKE_PNPM_MODE", "hold")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn first terminal install");
        let mut line = String::new();
        BufReader::new(first.stdout.take().expect("stdout"))
            .read_line(&mut line)
            .expect("read LOCKS_ACQUIRED");
        assert_eq!(line.trim(), "LOCKS_ACQUIRED");

        let second = std::process::Command::new("/bin/sh")
            .arg(&script_path)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dir_b)
            .env("PATH", &path_env)
            .stdin(Stdio::null())
            .output()
            .expect("run second terminal install");
        assert!(!second.status.success());
        assert!(
            String::from_utf8_lossy(&second.stderr).contains("another fleet change or install"),
            "{}",
            String::from_utf8_lossy(&second.stderr)
        );
        assert_eq!(first.wait().expect("wait first").code(), Some(42));

        // 5. A failed build whose pnpm spawned a surviving background helper must NOT keep
        // either change.lock or the folder install-lock held after install-app.sh exits.
        let helper_pid_file = dir.path().join("helper.pid");
        let failed = std::process::Command::new("/bin/sh")
            .arg(&script_path)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dir_a)
            .env("PATH", &path_env)
            .env("FAKE_PNPM_MODE", "spawn-helper")
            .env("HELPER_PID_FILE", &helper_pid_file)
            .stdin(Stdio::null())
            .output()
            .expect("run failing install-app.sh with background helper");
        assert_eq!(failed.status.code(), Some(42));

        let helper_pid = std::fs::read_to_string(&helper_pid_file)
            .expect("helper pid")
            .trim()
            .to_string();
        let change_probe = std::fs::File::open(&change_lock).expect("open change.lock");
        let dir_probe =
            std::fs::File::open(dir_a.join(".Runner Dashboard.app.install-lock")).expect("open install-lock");
        let change_lock_res = change_probe.try_lock();
        let dir_lock_res = dir_probe.try_lock();
        // Clean up the surviving background helper before asserting.
        let _ = std::process::Command::new("/bin/kill")
            .args(["-KILL", &helper_pid])
            .status();
        change_lock_res.expect("background build helper must not retain change.lock after installer exits");
        dir_lock_res.expect("background build helper must not retain folder install-lock after installer exits");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn install_script_sigterm_terminates_body_before_releasing_locks() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::fs::PermissionsExt;

        let script_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/install-app.sh");
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let change_lock = home.join("Library/Application Support/dev.runnerdashboard.app/change.lock");
        std::fs::create_dir_all(change_lock.parent().expect("lock parent")).expect("create lock dir");
        let dest_dir = dir.path().join("Apps");
        let fake_bin = dir.path().join("bin");
        std::fs::create_dir_all(&dest_dir).expect("create dest_dir");
        std::fs::create_dir_all(&fake_bin).expect("create fake_bin");

        let pnpm_pid_file = dir.path().join("pnpm.pid");
        let grandchild_pid_file = dir.path().join("grandchild.pid");
        let setsid_pid_file = dir.path().join("setsid.pid");
        let setsid_devnull_pid_file = dir.path().join("setsid-devnull.pid");
        let survived_marker = dir.path().join("survived");

        // Fake `pnpm` that ignores SIGTERM and spawns:
        // 1. a same-group grandchild,
        // 2. a double-forked new-session helper with fds 3..64 closed (mimicking Python
        //    `subprocess.Popen(start_new_session=True, close_fds=True)`), and
        // 3. a child in a new session with fds 3..64 closed AND stdin redirected to /dev/null
        //    (verifying the process-tree walk catches even DEVNULL + close_fds + setsid).
        let fake_pnpm = fake_bin.join("pnpm");
        std::fs::write(
            &fake_pnpm,
            r#"#!/bin/sh
trap '' TERM
printf '%s' "$$" > "$PNPM_PID_FILE"
sleep 30 </dev/null >/dev/null 2>&1 &
printf '%s' "$!" > "$GRANDCHILD_PID_FILE"
perl -MPOSIX -e '
  my $pid = fork();
  exit 0 if $pid;
  POSIX::setsid() > 0 or die $!;
  for my $fd (3..64) { POSIX::close($fd); }
  open(my $f, ">", $ENV{SETSID_PID_FILE}) or die $!;
  print $f $$;
  close($f);
  open(STDOUT, ">", "/dev/null");
  open(STDERR, ">", "/dev/null");
  sleep 5;
  open(my $m, ">", $ENV{SURVIVED_MARKER});
  print $m "setsid-closefds-wrote";
  close($m);
  sleep 20;
'
perl -MPOSIX -e '
  POSIX::setsid() > 0 or die $!;
  for my $fd (3..64) { POSIX::close($fd); }
  open(my $f, ">", $ENV{SETSID_DEVNULL_PID_FILE}) or die $!;
  print $f $$;
  close($f);
  open(STDIN, "<", "/dev/null");
  open(STDOUT, ">", "/dev/null");
  open(STDERR, ">", "/dev/null");
  sleep 5;
  open(my $m, ">", $ENV{SURVIVED_MARKER});
  print $m "setsid-devnull-wrote";
  close($m);
  sleep 20;
' &
echo "BUILD_STARTED"
sleep 5
printf 'survived' > "$SURVIVED_MARKER"
exit 42
"#,
        )
        .expect("write fake pnpm");
        std::fs::set_permissions(&fake_pnpm, std::fs::Permissions::from_mode(0o755)).expect("chmod fake pnpm");
        let path_env = format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap_or_default());

        let mut child = std::process::Command::new("/bin/sh")
            .arg(&script_path)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dest_dir)
            .env("PATH", &path_env)
            .env("PNPM_PID_FILE", &pnpm_pid_file)
            .env("GRANDCHILD_PID_FILE", &grandchild_pid_file)
            .env("SETSID_PID_FILE", &setsid_pid_file)
            .env("SETSID_DEVNULL_PID_FILE", &setsid_devnull_pid_file)
            .env("SURVIVED_MARKER", &survived_marker)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn install-app.sh");

        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("stdout"))
            .read_line(&mut line)
            .expect("read BUILD_STARTED");
        assert_eq!(line.trim(), "BUILD_STARTED");

        // Wait briefly for both setsid helpers to write their PIDs before sending SIGTERM.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !setsid_pid_file.exists() || !setsid_devnull_pid_file.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "setsid helpers never wrote their PIDs"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Send SIGTERM directly to the installer PID.
        let kill_status = std::process::Command::new("/bin/kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .expect("send SIGTERM");
        assert!(kill_status.success());

        let status = child.wait().expect("wait install-app.sh");
        assert!(!status.success(), "terminated installer must exit non-zero");

        let pnpm_pid = std::fs::read_to_string(&pnpm_pid_file)
            .expect("pnpm pid")
            .trim()
            .to_string();
        let grandchild_pid = std::fs::read_to_string(&grandchild_pid_file)
            .expect("grandchild pid")
            .trim()
            .to_string();
        let setsid_pid = std::fs::read_to_string(&setsid_pid_file)
            .expect("setsid pid")
            .trim()
            .to_string();
        let setsid_devnull_pid = std::fs::read_to_string(&setsid_devnull_pid_file)
            .expect("setsid devnull pid")
            .trim()
            .to_string();

        // Fake pnpm, its same-group grandchild, and both setsid helpers must all be dead.
        let probe_alive = |pid: &str| {
            std::process::Command::new("/bin/kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status()
                .expect("probe pid")
                .success()
        };
        let pnpm_alive = probe_alive(&pnpm_pid);
        let grandchild_alive = probe_alive(&grandchild_pid);
        let setsid_alive = probe_alive(&setsid_pid);
        let setsid_devnull_alive = probe_alive(&setsid_devnull_pid);
        for (alive, pid) in [
            (pnpm_alive, &pnpm_pid),
            (grandchild_alive, &grandchild_pid),
            (setsid_alive, &setsid_pid),
            (setsid_devnull_alive, &setsid_devnull_pid),
        ] {
            if alive {
                let _ = std::process::Command::new("/bin/kill").args(["-KILL", pid]).status();
            }
        }
        assert!(
            !pnpm_alive,
            "build child must be dead before install-app.sh releases locks"
        );
        assert!(
            !grandchild_alive,
            "build grandchild must be dead before install-app.sh releases locks"
        );
        assert!(
            !setsid_alive,
            "double-forked setsid+close_fds build helper must be dead before install-app.sh releases locks"
        );
        assert!(
            !setsid_devnull_alive,
            "setsid+devnull+close_fds build helper must be dead before install-app.sh releases locks"
        );
        assert!(
            !survived_marker.exists(),
            "installer body or build helper must not write after SIGTERM"
        );

        // Both locks are cleanly released after the terminated installer exits.
        let change_probe = std::fs::File::open(&change_lock).expect("open change.lock");
        let dir_probe =
            std::fs::File::open(dest_dir.join(".Runner Dashboard.app.install-lock")).expect("open install-lock");
        change_probe
            .try_lock()
            .expect("change.lock must be free after SIGTERM cleanup");
        dir_probe
            .try_lock()
            .expect("folder install-lock must be free after SIGTERM cleanup");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn install_script_handles_ditto_helper_osascript_cancel_and_swap_sigterm() {
        use std::os::unix::fs::PermissionsExt;

        let script_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/install-app.sh");
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let change_lock = home.join("Library/Application Support/dev.runnerdashboard.app/change.lock");
        std::fs::create_dir_all(change_lock.parent().expect("lock parent")).expect("create lock dir");
        let dest_dir = dir.path().join("Apps");
        let fake_bin = dir.path().join("bin");
        let fake_repo = dir.path().join("repo");
        let fake_scripts = fake_repo.join("scripts");
        let fake_built = fake_repo.join("target/release/bundle/macos/Runner Dashboard.app/Contents");
        std::fs::create_dir_all(&dest_dir).expect("create dest_dir");
        std::fs::create_dir_all(&fake_bin).expect("create fake_bin");
        std::fs::create_dir_all(&fake_scripts).expect("create fake_scripts");
        std::fs::create_dir_all(&fake_built).expect("create fake_built");
        std::fs::write(
            fake_built.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>0.0.1</string></dict></plist>
"#,
        )
        .expect("write Info.plist");
        let repo_script = fake_scripts.join("install-app.sh");
        std::fs::copy(&script_path, &repo_script).expect("copy install-app.sh");

        let write_exec = |name: &str, body: &str| {
            let p = fake_bin.join(name);
            std::fs::write(&p, body).expect("write fake bin");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod fake bin");
            p
        };

        write_exec("codesign", "#!/bin/sh\nexit 0\n");
        let path_env = format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap_or_default());

        // 1. Failing `ditto` that spawns a detached helper must NOT retain either lock, AND
        //    an existing `.previous` backup must be preserved when the destination app is missing.
        let backup = dest_dir.join(".Runner Dashboard.app.previous");
        std::fs::create_dir_all(&backup).expect("create backup");
        let ditto_helper_pid = dir.path().join("ditto-helper.pid");
        write_exec(
            "ditto",
            r#"#!/bin/sh
case "${FAKE_DITTO_MODE:-copy}" in
  fail-helper)
    sleep 10 </dev/null >/dev/null 2>&1 &
    printf '%s' "$!" > "$DITTO_HELPER_PID"
    exit 42
    ;;
  hold-for-sigkill)
    printf '%s' "$$" > "$DITTO_PID_FILE"
    printf '%s' "$PPID" > "$DITTO_SUP_PID_FILE"
    printf 'started' > "$DITTO_STARTED"
    i=0
    while [ ! -f "$DITTO_RELEASE" ] && [ "$i" -lt 200 ]; do
      i=$((i + 1))
      sleep 0.05
    done
    exec cp -R "$1" "$2"
    ;;
  *)
    exec cp -R "$1" "$2"
    ;;
esac
"#,
        );
        let out = std::process::Command::new("/bin/sh")
            .arg(&repo_script)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dest_dir)
            .env("SKIP_BUILD", "1")
            .env("FAKE_DITTO_MODE", "fail-helper")
            .env("DITTO_HELPER_PID", &ditto_helper_pid)
            .env("PATH", &path_env)
            .stdin(Stdio::null())
            .output()
            .expect("run install-app.sh with failing ditto");
        assert_eq!(out.status.code(), Some(42));
        assert!(
            backup.exists(),
            ".previous backup must be preserved when destination app is missing"
        );
        let hpid = std::fs::read_to_string(&ditto_helper_pid)
            .expect("ditto helper pid")
            .trim()
            .to_string();
        let change_probe = std::fs::File::open(&change_lock).expect("open change.lock");
        let dir_probe =
            std::fs::File::open(dest_dir.join(".Runner Dashboard.app.install-lock")).expect("open install-lock");
        let c_res = change_probe.try_lock();
        let d_res = dir_probe.try_lock();
        let _ = std::process::Command::new("/bin/kill").args(["-KILL", &hpid]).status();
        c_res.expect("ditto helper must not retain change.lock");
        d_res.expect("ditto helper must not retain install-lock");
        drop(change_probe);
        drop(dir_probe);

        // 2. SIGTERM during `osascript` status query cancels promptly and frees both locks.
        let osa_started = dir.path().join("osa.started");
        let osa_pid_file = dir.path().join("osa.pid");
        write_exec(
            "osascript",
            r#"#!/bin/sh
if [ "${FAKE_OSA_MODE:-idle}" = "hang" ]; then
  printf '%s' "$$" > "$OSA_PID_FILE"
  printf 'started' > "$OSA_STARTED"
  sleep 20
fi
echo "false"
"#,
        );
        let mut child = std::process::Command::new("/bin/sh")
            .arg(&repo_script)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dest_dir)
            .env("SKIP_BUILD", "1")
            .env("FAKE_OSA_MODE", "hang")
            .env("OSA_STARTED", &osa_started)
            .env("OSA_PID_FILE", &osa_pid_file)
            .env("PATH", &path_env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn install-app.sh for osascript cancel");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !osa_started.exists() {
            assert!(std::time::Instant::now() < deadline, "osascript never started");
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let start_cancel = std::time::Instant::now();
        let _ = std::process::Command::new("/bin/kill")
            .args(["-TERM", &child.id().to_string()])
            .status();
        let status = child.wait().expect("wait cancelled installer");
        assert!(!status.success());
        // Cleanup finds stray children with up to three `lsof` scans of every process's open files.
        // Each scan takes about 0.7 s on a busy Mac, so cancelling takes 2.5 to 3.5 s there.
        assert!(
            start_cancel.elapsed() < std::time::Duration::from_secs(6),
            "SIGTERM during osascript query should cancel promptly, took {:?}",
            start_cancel.elapsed()
        );
        let opid = std::fs::read_to_string(&osa_pid_file)
            .expect("osa pid")
            .trim()
            .to_string();
        let osa_alive = std::process::Command::new("/bin/kill")
            .args(["-0", &opid])
            .stderr(Stdio::null())
            .status()
            .expect("probe osa")
            .success();
        if osa_alive {
            let _ = std::process::Command::new("/bin/kill").args(["-KILL", &opid]).status();
        }
        assert!(!osa_alive, "osascript child must be dead after SIGTERM");

        // 3. Process-group SIGINT (Terminal Ctrl-C) arriving right after the first swap rename
        //    must NOT kill `mv` or leave the installed bundle missing at DEST_DIR/Runner Dashboard.app.
        let installed = dest_dir.join("Runner Dashboard.app");
        std::fs::create_dir_all(&installed).expect("create existing app");
        let mv_count = dir.path().join("mv.count");
        write_exec(
            "mv",
            r#"#!/bin/sh
/bin/mv "$@"
rc=$?
if [ "$rc" -eq 0 ] && [ ! -f "$MV_COUNT" ]; then
  printf '1' > "$MV_COUNT"
  # Send SIGINT to the entire installer process group (Terminal Ctrl-C) right after app -> .previous.
  /bin/kill -INT "-$INSTALLER_PGID" 2>/dev/null || true
fi
exit "$rc"
"#,
        );
        let swap_out = std::process::Command::new("perl")
            .args([
                "-e",
                "setpgrp(0, 0); $ENV{INSTALLER_PGID} = $$; exec '/bin/sh', $ARGV[0] or die $!",
                &repo_script.to_string_lossy(),
            ])
            .env("HOME", &home)
            .env("INSTALL_DIR", &dest_dir)
            .env("SKIP_BUILD", "1")
            .env("FAKE_OSA_MODE", "idle")
            .env("MV_COUNT", &mv_count)
            .env("PATH", &path_env)
            .stdin(Stdio::null())
            .output()
            .expect("run swap process-group SIGINT test");
        assert!(
            !swap_out.status.success(),
            "deferred process-group SIGINT should terminate installer after swap"
        );
        assert!(
            installed.join("Contents/Info.plist").exists(),
            "installed bundle must be present after Ctrl-C (process-group SIGINT) during swap"
        );
        assert!(
            !backup.exists(),
            ".previous backup should be cleaned up once the new bundle is in place"
        );
        std::fs::File::open(&change_lock)
            .expect("open change.lock")
            .try_lock()
            .expect("change.lock must be free after deferred SIGINT");

        // 4. SIGKILL to the installer shell during `ditto` staging must keep both locks held
        //    until `ditto` itself finishes, blocking concurrent retries into the same folder.
        let ditto_started = dir.path().join("ditto.started");
        let ditto_release = dir.path().join("ditto.release");
        let ditto_pid_file = dir.path().join("ditto.pid");
        let ditto_sup_pid_file = dir.path().join("ditto-sup.pid");
        let mut doomed = std::process::Command::new("/bin/sh")
            .arg(&repo_script)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dest_dir)
            .env("SKIP_BUILD", "1")
            .env("FAKE_DITTO_MODE", "hold-for-sigkill")
            .env("DITTO_STARTED", &ditto_started)
            .env("DITTO_RELEASE", &ditto_release)
            .env("DITTO_PID_FILE", &ditto_pid_file)
            .env("DITTO_SUP_PID_FILE", &ditto_sup_pid_file)
            .env("PATH", &path_env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn install-app.sh for SIGKILL staging test");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ditto_started.exists() {
            assert!(std::time::Instant::now() < deadline, "ditto never started");
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let _ = std::process::Command::new("/bin/kill")
            .args(["-KILL", &doomed.id().to_string()])
            .status();
        let _ = doomed.wait().expect("reap SIGKILLed installer shell");

        // While ditto is still running after shell SIGKILL, a retry must be blocked.
        let retry_blocked = std::process::Command::new("/bin/sh")
            .arg(&repo_script)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dest_dir)
            .env("SKIP_BUILD", "1")
            .env("FAKE_OSA_MODE", "idle")
            .env("PATH", &path_env)
            .stdin(Stdio::null())
            .output()
            .expect("run retry during surviving ditto");
        assert!(
            !retry_blocked.status.success(),
            "retry must stay blocked while ditto is still copying after shell SIGKILL"
        );
        assert!(
            String::from_utf8_lossy(&retry_blocked.stderr).contains("another fleet change or install"),
            "{}",
            String::from_utf8_lossy(&retry_blocked.stderr)
        );

        // Once ditto finishes, the Perl supervisor exits and releases both locks cleanly.
        std::fs::write(&ditto_release, "go").expect("release ditto");
        let free_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut locks_freed = false;
        while std::time::Instant::now() < free_deadline {
            let cp = std::fs::File::open(&change_lock).expect("open change.lock");
            let dp =
                std::fs::File::open(dest_dir.join(".Runner Dashboard.app.install-lock")).expect("open install-lock");
            if cp.try_lock().is_ok() && dp.try_lock().is_ok() {
                locks_freed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            locks_freed,
            "both locks must release once ditto exits after shell SIGKILL"
        );

        // 5. SIGKILL to ONLY the step supervisor (`_run_step_perl`) while the installer shell
        //    is still alive must clean up the surviving `ditto` process group BEFORE the shell
        //    exits under `set -e` and releases both locks.
        std::fs::remove_file(&ditto_started).expect("rm ditto.started");
        std::fs::remove_file(&ditto_release).expect("rm ditto.release");
        std::fs::remove_file(&ditto_pid_file).expect("rm ditto.pid");
        std::fs::remove_file(&ditto_sup_pid_file).expect("rm ditto-sup.pid");
        let mut sup_loss = std::process::Command::new("/bin/sh")
            .arg(&repo_script)
            .env("HOME", &home)
            .env("INSTALL_DIR", &dest_dir)
            .env("SKIP_BUILD", "1")
            .env("FAKE_DITTO_MODE", "hold-for-sigkill")
            .env("DITTO_STARTED", &ditto_started)
            .env("DITTO_RELEASE", &ditto_release)
            .env("DITTO_PID_FILE", &ditto_pid_file)
            .env("DITTO_SUP_PID_FILE", &ditto_sup_pid_file)
            .env("PATH", &path_env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn install-app.sh for supervisor loss test");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ditto_started.exists() {
            assert!(std::time::Instant::now() < deadline, "second ditto never started");
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let sup_pid = std::fs::read_to_string(&ditto_sup_pid_file)
            .expect("sup pid")
            .trim()
            .to_string();
        let d_pid = std::fs::read_to_string(&ditto_pid_file)
            .expect("ditto pid")
            .trim()
            .to_string();
        let _ = std::process::Command::new("/bin/kill")
            .args(["-KILL", &sup_pid])
            .status();
        let sup_loss_status = sup_loss.wait().expect("wait installer after supervisor SIGKILL");
        assert!(!sup_loss_status.success());

        let ditto_still_alive = std::process::Command::new("/bin/kill")
            .args(["-0", &d_pid])
            .stderr(Stdio::null())
            .status()
            .expect("probe ditto")
            .success();
        if ditto_still_alive {
            let _ = std::process::Command::new("/bin/kill").args(["-KILL", &d_pid]).status();
        }
        assert!(
            !ditto_still_alive,
            "installer shell must stop surviving ditto before releasing locks after supervisor death"
        );
        std::fs::File::open(&change_lock)
            .expect("open change.lock")
            .try_lock()
            .expect("change.lock must be free after supervisor-loss cleanup");
    }
}
