//! Handing a stuck job or a Fleet finding to a T3 Code agent thread through the `t3` CLI. This
//! is a local action on this Mac: it changes no machine, runner or GitHub setting.
//!
//! T3 Code picks the project from a folder path or a project ID. A repository is matched to a
//! local checkout first: `<projects>/<name>` or `<projects>/<group>/<name>` whose `origin`
//! remote is that repository.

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
/// Set to the T3 project folder for findings with no repository and no setting. Defaults to
/// `~/.t3/scratch`.
pub const T3_SCRATCH_DIR_ENV: &str = "RUNNER_DASHBOARD_T3_SCRATCH";

/// Every link Fleet opens for a thread starts with this.
const THREAD_LINK_PREFIX: &str = "https://app.t3.codes/threads/";

/// How long `t3 thread start` may take. It returns once the thread exists.
const START_TIMEOUT: Duration = Duration::from_secs(30);

/// What happened when Fleet handed a stuck job to T3 Code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum T3Handoff {
    /// T3 Code started the thread. `project_dir` is the folder or project ID whose project got
    /// it. `thread_url` opens the thread, when T3 Code said where it is.
    Started {
        thread_id: String,
        project_dir: String,
        thread_url: Option<String>,
    },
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
    #[error(
        "Fleet found no T3 project for this item. Set a default T3 project in Settings, or copy the brief and start the thread yourself."
    )]
    NoProject,
    #[error(
        "The default T3 project in Settings, {0}, isn't a folder on this Mac. Fix it in Settings, or copy the brief."
    )]
    MissingProject(String),
    #[error("T3 Code couldn't start the thread. {0}")]
    Failed(String),
    #[error("T3 Code couldn't open the project. {0}")]
    OpenFailed(String),
}

/// Where the `t3` binary, the local checkouts and T3 Code's data are.
#[derive(Debug, Clone)]
pub struct T3Paths {
    pub t3: PathBuf,
    pub projects: PathBuf,
    /// The folder for findings with no other project.
    pub scratch: PathBuf,
    /// T3 Code's data folder, which holds `userdata/environment-id`.
    pub t3_home: PathBuf,
    pub home: Option<PathBuf>,
    /// How long `t3 thread start` may take.
    pub start_timeout: Duration,
}

impl T3Paths {
    /// GUI apps get a minimal PATH, so common install locations are checked before PATH.
    pub fn find() -> Result<Self, T3Error> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let projects = std::env::var_os(PROJECTS_DIR_ENV)
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join("projects")))
            .unwrap_or_else(|| PathBuf::from("projects"));
        let t3_home = std::env::var_os("T3CODE_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".t3")))
            .unwrap_or_else(|| PathBuf::from(".t3"));
        let scratch = std::env::var_os(T3_SCRATCH_DIR_ENV).map_or_else(|| t3_home.join("scratch"), PathBuf::from);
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
            scratch,
            t3_home,
            home,
            start_timeout: START_TIMEOUT,
        })
    }
}

/// Live readiness of the local `t3` CLI and the default project `Fix with agent` resolves to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct T3Status {
    pub installed: bool,
    pub t3_path: Option<String>,
    /// The folder or project ID Fleet uses when a finding has no repository checkout.
    pub resolved_project: Option<String>,
    /// True when `resolved_project` came from the user's Settings override rather than auto-detection.
    pub using_override: bool,
    /// Plain-English problem if `t3` isn't installed or the configured fallback folder is missing.
    pub problem: Option<String>,
}

/// Checks whether `t3` is installed and which fallback project `Fix with agent` will use.
pub async fn status(configured_project: Option<&str>, inventory_org: Option<&str>) -> T3Status {
    let using_override = configured_project.is_some_and(|p| !p.trim().is_empty());
    let paths = match T3Paths::find() {
        Ok(paths) => paths,
        Err(err) => {
            return T3Status {
                installed: false,
                t3_path: None,
                resolved_project: None,
                using_override,
                problem: Some(err.to_string()),
            };
        }
    };
    let t3_path = Some(paths.t3.display().to_string());
    match issue_project(&paths, None, configured_project, inventory_org).await {
        Ok(project) => T3Status {
            installed: true,
            t3_path,
            resolved_project: Some(project),
            using_override,
            problem: None,
        },
        Err(err) => T3Status {
            installed: true,
            t3_path,
            resolved_project: None,
            using_override,
            problem: Some(err.to_string()),
        },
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
    run_start(paths, &dir.display().to_string(), &format!("Stuck job: {title}"), brief).await
}

/// Where a thread for a Fleet finding starts, by the first rule that gives a project:
/// 1. The checkout of `repo` under the projects folder.
/// 2. `configured_project`, the Settings value: a folder (`~/` expands) or a T3 project ID.
/// 3. The checkout of `<inventory_org>/fleet`, then `<inventory_org>/homelab`.
/// 4. The scratch folder, when it exists.
pub async fn issue_project(
    paths: &T3Paths,
    repo: Option<&str>,
    configured_project: Option<&str>,
    inventory_org: Option<&str>,
) -> Result<String, T3Error> {
    if let Some(repo) = repo
        && let Some(dir) = find_checkout(&paths.projects, repo).await
    {
        return Ok(dir.display().to_string());
    }
    if let Some(project) = configured_project.map(str::trim).filter(|p| !p.is_empty()) {
        if project.starts_with('-') {
            return Err(T3Error::Failed("The default T3 project can't start with '-'.".into()));
        }
        if !(project.starts_with('/') || project.starts_with('~') || project.starts_with('.')) {
            return Ok(project.to_string());
        }
        let dir = match (project.strip_prefix("~/"), &paths.home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(project),
        };
        return if dir.is_dir() {
            Ok(dir.display().to_string())
        } else {
            Err(T3Error::MissingProject(project.to_string()))
        };
    }
    if let Some(org) = inventory_org {
        for name in ["fleet", "homelab"] {
            if let Some(dir) = find_checkout(&paths.projects, &format!("{org}/{name}")).await {
                return Ok(dir.display().to_string());
            }
        }
    }
    if paths.scratch.is_dir() {
        return Ok(paths.scratch.display().to_string());
    }
    Err(T3Error::NoProject)
}

/// Starts a T3 Code thread for a Fleet finding in the project [`issue_project`] picks.
pub async fn start_issue_thread(
    paths: &T3Paths,
    repo: Option<&str>,
    configured_project: Option<&str>,
    inventory_org: Option<&str>,
    title: &str,
    brief: &str,
) -> Result<T3Handoff, T3Error> {
    let project = issue_project(paths, repo, configured_project, inventory_org).await?;
    run_start(paths, &project, &format!("Fleet: {title}"), brief).await
}

/// Focuses `project_dir` in the running T3 Code desktop app.
pub async fn open_project(paths: &T3Paths, project_dir: &str) -> Result<(), T3Error> {
    let project_dir = project_dir.trim();
    if project_dir.is_empty() {
        return Err(T3Error::OpenFailed(
            "Fleet doesn't know which project the thread is in.".into(),
        ));
    }
    if project_dir.starts_with('-') {
        return Err(T3Error::OpenFailed(
            "The T3 project path or ID can't start with '-'.".into(),
        ));
    }
    let mut command = Command::new(&paths.t3);
    command.arg("app").arg(project_dir);
    let out = cli::output(command, CLI_TIMEOUT).await.map_err(|e| match e {
        CliError::Spawn(e) => T3Error::OpenFailed(format!("Fleet couldn't run t3: {e}.")),
        CliError::TimedOut(limit) => T3Error::OpenFailed(format!(
            "T3 Code didn't open within {} seconds. Open it yourself.",
            limit.as_secs()
        )),
    })?;
    if out.status.success() {
        return Ok(());
    }
    Err(T3Error::OpenFailed(failure_detail(&out)))
}

/// `url` when it is a T3 Code thread link: `https://app.t3.codes/threads/<env>/<thread>` with
/// two non-empty ID segments (plain ID characters plus `%3A`/`%3a` for colon-prefixed IDs,
/// never encoded dots or slashes that could normalize the path).
pub fn thread_link(url: &str) -> Option<&str> {
    let rest = url.strip_prefix(THREAD_LINK_PREFIX)?;
    let mut segments = rest.split('/');
    let (Some(env), Some(thread), None) = (segments.next(), segments.next(), segments.next()) else {
        return None;
    };
    (is_plain_link_segment(env) && is_plain_link_segment(thread)).then_some(url)
}

fn is_plain_link_segment(segment: &str) -> bool {
    if segment.is_empty() {
        return false;
    }
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if bytes.get(i + 1) == Some(&b'3') && matches!(bytes.get(i + 2), Some(b'a' | b'A')) {
                i += 3;
                continue;
            }
            return false;
        }
        if bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_') {
            i += 1;
            continue;
        }
        return false;
    }
    true
}

/// The thread's link from `t3 thread show`, or one built from T3 Code's environment ID.
async fn thread_url(paths: &T3Paths, thread_id: &str) -> Option<String> {
    if thread_id.is_empty() || thread_id.starts_with('-') {
        return None;
    }
    #[derive(Deserialize)]
    struct Shown {
        thread: Thread,
    }
    #[derive(Deserialize)]
    struct Thread {
        link: Option<String>,
    }
    let mut command = Command::new(&paths.t3);
    command
        .args(["thread", "show", "--json", "--messages", "0"])
        .arg(thread_id);
    let shown = cli::output(command, CLI_TIMEOUT)
        .await
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<Shown>(&out.stdout).ok())
        .and_then(|shown| shown.thread.link);
    let built = || {
        let environment = std::fs::read_to_string(paths.t3_home.join("userdata/environment-id")).ok()?;
        Some(format!("{THREAD_LINK_PREFIX}{}/{thread_id}", environment.trim()))
    };
    shown
        .filter(|link| thread_link(link).is_some())
        .or_else(|| built().filter(|link| thread_link(link).is_some()))
}

fn failure_detail(out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    [stderr.trim(), stdout.trim()]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("t3 exited without a message.")
        .to_string()
}

/// Runs `t3 thread start` with the brief on stdin and the title as one argument, never a shell.
async fn run_start(paths: &T3Paths, project: &str, title: &str, brief: &str) -> Result<T3Handoff, T3Error> {
    if project.starts_with('-') {
        return Err(T3Error::Failed("The T3 Code project can't start with '-'.".into()));
    }
    let mut command = Command::new(&paths.t3);
    command
        .args(["thread", "start", "--json", "--title"])
        .arg(title)
        .arg(project)
        .arg("-");
    let out = match output_with_stdin(command, brief.as_bytes(), paths.start_timeout).await {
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
        return Err(T3Error::Failed(failure_detail(&out)));
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Launched {
        thread_id: String,
    }
    Ok(match serde_json::from_slice::<Launched>(&out.stdout) {
        Ok(launched) => T3Handoff::Started {
            thread_url: thread_url(paths, &launched.thread_id).await,
            thread_id: launched.thread_id,
            project_dir: project.to_string(),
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
