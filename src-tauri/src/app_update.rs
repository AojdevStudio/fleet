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
    use super::*;

    const MAIN: &str = "ad93dbb0d054c074089e1664f52afa9a7096eae5";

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

    #[cfg(unix)]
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
        let survived_marker = dir.path().join("survived");

        // Fake `pnpm` that ignores SIGTERM and spawns a grandchild in its process group,
        // so `install-app.sh` must kill the whole child process group and wait for it
        // before exiting and releasing change.lock / .install-lock.
        let fake_pnpm = fake_bin.join("pnpm");
        std::fs::write(
            &fake_pnpm,
            r#"#!/bin/sh
trap '' TERM
printf '%s' "$$" > "$PNPM_PID_FILE"
sleep 30 </dev/null >/dev/null 2>&1 &
printf '%s' "$!" > "$GRANDCHILD_PID_FILE"
echo "BUILD_STARTED"
sleep 1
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

        // Send SIGTERM directly to the installer PID (Codex regression: a split supervisor
        // exited on SIGTERM and released both locks while the install body kept running).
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

        // Both fake pnpm and its grandchild must already be dead before install-app.sh exited.
        let pnpm_alive = std::process::Command::new("/bin/kill")
            .args(["-0", &pnpm_pid])
            .stderr(Stdio::null())
            .status()
            .expect("probe pnpm")
            .success();
        let grandchild_alive = std::process::Command::new("/bin/kill")
            .args(["-0", &grandchild_pid])
            .stderr(Stdio::null())
            .status()
            .expect("probe grandchild")
            .success();
        if pnpm_alive {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-KILL", &pnpm_pid])
                .status();
        }
        if grandchild_alive {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-KILL", &grandchild_pid])
                .status();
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
            !survived_marker.exists(),
            "installer body must not continue after SIGTERM"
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
}
