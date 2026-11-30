//! Keeps the app on the newest `main`. `scripts/install-app.sh` builds the app with the commit
//! in `RUNNER_DASHBOARD_COMMIT`. The check compares it with GitHub's `main`, and the update
//! runs `scripts/update-app.sh` in the checkout the app was built from. That script quits
//! this app, installs the new build and opens it again.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use tokio::process::Command;

/// The commit this build came from, with `-dirty` for uncommitted changes. Unset in dev builds.
const BUILD_COMMIT: Option<&str> = option_env!("RUNNER_DASHBOARD_COMMIT");
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum AppUpdate {
    /// Built without `install-app.sh`, so there is no commit to compare.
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

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// GUI apps get a minimal PATH, so the build tools' usual homes go first.
fn tool_path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let current = std::env::var("PATH").unwrap_or_default();
    format!("/opt/homebrew/bin:/usr/local/bin:{home}/.cargo/bin:{home}/Library/pnpm:{home}/.local/bin:{current}")
}

pub async fn check() -> AppUpdate {
    let Some(current) = BUILD_COMMIT else {
        return AppUpdate::Development;
    };
    let current = current.to_string();
    match latest_main().await {
        Ok(latest) => compare(current, latest),
        Err(error) => AppUpdate::CheckFailed { current, error },
    }
}

fn compare(current: String, latest: String) -> AppUpdate {
    let commit = current.trim_end_matches("-dirty");
    if !commit.is_empty() && latest.starts_with(commit) {
        AppUpdate::UpToDate { current }
    } else {
        AppUpdate::Available { current, latest }
    }
}

async fn latest_main() -> Result<String, String> {
    let mut command = Command::new("git");
    command
        .args(["ls-remote", "origin", "refs/heads/main"])
        .current_dir(checkout())
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(CHECK_TIMEOUT, command.output())
        .await
        .map_err(|_| "GitHub didn't answer within 20 seconds.".to_string())?
        .map_err(|e| format!("Couldn't run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "Couldn't read main from GitHub: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .map(str::to_string)
        .ok_or_else(|| "GitHub has no main branch for this checkout's origin.".into())
}

/// Runs the update script. On success the script quits and reopens the app, so this returns
/// only when there was nothing to do or the update failed before the app quit.
pub async fn install(log_dir: PathBuf) -> Result<(), String> {
    std::fs::create_dir_all(&log_dir).map_err(|e| format!("Couldn't create {}: {e}", log_dir.display()))?;
    let log_path = log_dir.join("update.log");
    let log = std::fs::File::create(&log_path).map_err(|e| format!("Couldn't create {}: {e}", log_path.display()))?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;
    let mut command = Command::new("/bin/sh");
    command
        .arg("scripts/update-app.sh")
        .current_dir(checkout())
        .env("PATH", tool_path())
        .env("RELAUNCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err)
        // Its own process group, so the script outlives this app when it quits it.
        .process_group(0);
    let status = command
        .status()
        .await
        .map_err(|e| format!("Couldn't start the update: {e}"))?;
    if status.success() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&log_path).unwrap_or_default();
    let tail: Vec<&str> = text.lines().rev().take(4).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    Err(format!(
        "The update failed. The full log is {}.\n{}",
        log_path.display(),
        tail.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_commit_is_up_to_date() {
        let latest = "ad93dbb0d054c074089e1664f52afa9a7096eae5".to_string();
        assert_eq!(
            compare("ad93dbb0d054".into(), latest.clone()),
            AppUpdate::UpToDate {
                current: "ad93dbb0d054".into()
            }
        );
        assert_eq!(
            compare("ad93dbb0d054-dirty".into(), latest),
            AppUpdate::UpToDate {
                current: "ad93dbb0d054-dirty".into()
            }
        );
    }

    #[test]
    fn another_commit_is_an_update() {
        let latest = "1169379aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
        assert_eq!(
            compare("ad93dbb0d054".into(), latest.clone()),
            AppUpdate::Available {
                current: "ad93dbb0d054".into(),
                latest
            }
        );
    }
}
