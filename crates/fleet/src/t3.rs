//! Handing a stuck job to a T3 Code agent thread through the `t3` CLI. This is a
//! local action on this Mac: it changes no machine, runner or GitHub setting.
//!
//! T3 Code picks the project from a folder path, so the job's repository is
//! matched to a local checkout first: `<projects>/<name>` or
//! `<projects>/<group>/<name>` whose `origin` remote is that repository.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use ts_rs::TS;

use crate::cli::{self, CLI_TIMEOUT, CliError};

/// Set to a `t3` binary path to use it instead of searching.
pub const T3_PATH_ENV: &str = "RUNNER_DASHBOARD_T3";
/// Set to the folder that holds local checkouts. Defaults to `~/projects`.
pub const PROJECTS_DIR_ENV: &str = "RUNNER_DASHBOARD_PROJECTS";

/// How long `t3 thread start` may take. It returns once the thread exists.
const START_TIMEOUT: Duration = Duration::from_secs(30);

/// What happened when Fleet handed a stuck job to T3 Code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum T3Handoff {
    /// T3 Code started the thread. `project_dir` is the checkout whose project got it.
    Started { thread_id: String, project_dir: String },
    /// T3 Code may have started a thread, so sending again could start a second one.
    Unconfirmed { message: String },
}

/// T3 Code started no thread.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum T3Error {
    #[error("The T3 Code command line tool (t3) isn't installed. Copy the brief and start the thread yourself.")]
    NotInstalled,
    #[error(
        "No GitHub checkout of {repo} was found in {root}, so Fleet can't tell which T3 project to use. Copy the brief and start the thread yourself."
    )]
    NoCheckout { repo: String, root: String },
    #[error("T3 Code couldn't start the thread. {0}")]
    Failed(String),
}

/// Where the `t3` binary and the local checkouts are.
#[derive(Debug, Clone)]
pub struct T3Paths {
    pub t3: PathBuf,
    pub projects: PathBuf,
}

impl T3Paths {
    /// GUI apps get a minimal PATH, so common install locations are checked before PATH.
    pub fn find() -> Result<Self, T3Error> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let projects = std::env::var_os(PROJECTS_DIR_ENV)
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join("projects")))
            .unwrap_or_else(|| PathBuf::from("projects"));
        let t3 = if let Some(p) = std::env::var_os(T3_PATH_ENV) {
            Some(PathBuf::from(p)).filter(|p| p.is_file())
        } else {
            let mut candidates: Vec<PathBuf> = Vec::new();
            if let Some(h) = &home {
                candidates.push(h.join(".local/bin/t3"));
            }
            candidates.push("/opt/homebrew/bin/t3".into());
            candidates.push("/usr/local/bin/t3".into());
            if let Some(path) = std::env::var_os("PATH") {
                candidates.extend(std::env::split_paths(&path).map(|p| p.join("t3")));
            }
            candidates.into_iter().find(|p| p.is_file())
        };
        Ok(Self {
            t3: t3.ok_or(T3Error::NotInstalled)?,
            projects,
        })
    }
}

/// Starts a T3 Code thread in the project for `repo` (`owner/name`). The brief goes
/// to `t3` on stdin and the title as one argument, never through a shell.
pub async fn start_thread(paths: &T3Paths, repo: &str, title: &str, brief: &str) -> Result<T3Handoff, T3Error> {
    let dir = find_checkout(&paths.projects, repo)
        .await
        .ok_or_else(|| T3Error::NoCheckout {
            repo: repo.to_string(),
            root: paths.projects.display().to_string(),
        })?;
    let mut command = Command::new(&paths.t3);
    command
        .args(["thread", "start", "--json", "--title"])
        .arg(format!("Stuck job: {title}"))
        .arg(&dir)
        .arg("-");
    let out = match output_with_stdin(command, brief.as_bytes(), START_TIMEOUT).await {
        Ok(out) => out,
        Err(CliError::Spawn(e)) => return Err(T3Error::Failed(format!("Fleet couldn't run t3: {e}."))),
        Err(CliError::TimedOut(limit)) => {
            return Ok(T3Handoff::Unconfirmed {
                message: format!(
                    "T3 Code didn't answer within {} seconds, so it may have started a thread. Check T3 Code before you send this job again.",
                    limit.as_secs()
                ),
            });
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let detail = [stderr.trim(), stdout.trim()]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or("t3 exited without a message.");
        return Err(T3Error::Failed(detail.to_string()));
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Launched {
        thread_id: String,
    }
    Ok(match serde_json::from_slice::<Launched>(&out.stdout) {
        Ok(launched) => T3Handoff::Started {
            thread_id: launched.thread_id,
            project_dir: dir.display().to_string(),
        },
        Err(_) => T3Handoff::Unconfirmed {
            message: "T3 Code may have started a thread, but its reply had no thread id. Check T3 Code before you send this job again.".into(),
        },
    })
}

/// The checkout of `repo` under `root`: `root/<name>` first, then `root/<group>/<name>`.
/// A folder counts only when its `origin` remote is that repository on github.com.
pub async fn find_checkout(root: &Path, repo: &str) -> Option<PathBuf> {
    let name = repo
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")?;
    let mut nested: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join(name))
        .collect();
    nested.sort();
    for dir in std::iter::once(root.join(name)).chain(nested) {
        if dir.is_dir()
            && origin_repo(&dir)
                .await
                .is_some_and(|(host, r)| host.eq_ignore_ascii_case("github.com") && r.eq_ignore_ascii_case(repo))
        {
            return Some(dir);
        }
    }
    None
}

async fn origin_repo(dir: &Path) -> Option<(String, String)> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(["remote", "get-url", "origin"]);
    let out = cli::output(command, CLI_TIMEOUT).await.ok()?;
    out.status
        .success()
        .then(|| repo_from_remote(String::from_utf8_lossy(&out.stdout).trim()))
        .flatten()
}

/// `git@github.com:Owner/Name.git` or `https://github.com/Owner/Name` -> (`github.com`, `Owner/Name`).
fn repo_from_remote(url: &str) -> Option<(String, String)> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.split_once('@').map_or(rest, |(_, rest)| rest);
    let (host, path) = rest.split_once([':', '/'])?;
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = path.rsplit('/');
    let name = parts.next().filter(|s| !s.is_empty())?;
    let owner = parts.next().filter(|s| !s.is_empty())?;
    Some((host.to_string(), format!("{owner}/{name}")))
}

/// Like [`cli::output`], with `input` written to the command's stdin.
async fn output_with_stdin(
    mut command: Command,
    input: &[u8],
    limit: Duration,
) -> Result<std::process::Output, CliError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let run = async {
        let mut child = command.spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("stdin unavailable"))?;
        let write = async {
            stdin.write_all(input).await?;
            drop(stdin);
            Ok::<_, std::io::Error>(())
        };
        let (written, out) = tokio::join!(write, child.wait_with_output());
        let out = out?;
        // A child that exits without reading closes the pipe. Its exit status says what happened.
        if out.status.success() {
            written?;
        }
        Ok(out)
    };
    tokio::time::timeout(limit, run)
        .await
        .map_err(|_| CliError::TimedOut(limit))?
        .map_err(CliError::Spawn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_urls_name_their_host_and_repository() {
        let parsed = |url| repo_from_remote(url).map(|(host, repo)| format!("{host} {repo}"));
        assert_eq!(
            parsed("git@github.com:AcmeDemo/web.git").as_deref(),
            Some("github.com AcmeDemo/web")
        );
        assert_eq!(
            parsed("https://github.com/acme-demo/web").as_deref(),
            Some("github.com acme-demo/web")
        );
        assert_eq!(
            parsed("ssh://git@github.com/acme-demo/web.git/").as_deref(),
            Some("github.com acme-demo/web")
        );
        assert_eq!(
            parsed("https://gitlab.com/acme-demo/web").as_deref(),
            Some("gitlab.com acme-demo/web")
        );
        assert_eq!(parsed("web"), None);
    }
}
