//! GitHub REST client for org runners and in-flight jobs. Every call reads, except
//! [`GithubClient::set_priority_label`], the one write.
//!
//! - Runners: `GET /orgs/{org}/actions/runners` (fine-grained PAT: org
//!   "Self-hosted runners: read"; classic: `admin:org`). A personal account has
//!   no organization runners, so its runners are listed per repository with
//!   `GET /repos/{o}/{r}/actions/runners` (repo "Administration: read"; classic: `repo`).
//! - Jobs: there is no org-wide jobs endpoint, so we list
//!   `GET /repos/{o}/{r}/actions/runs?status=queued|in_progress` per repo in scope,
//!   then `GET .../runs/{id}/jobs` (repo "Actions: read").
//! - Pull requests: `GET /repos/{o}/{r}/pulls?state=open` per repo with active jobs
//!   (repo "Pull requests: read"), to link each job to its open pull request.
//! - Priority: `POST` or `DELETE /repos/{o}/{r}/issues/{n}/labels` (repo "Pull requests: write"),
//!   only from the user's Prioritize toggle.
//! - Every GET is conditional (ETag); a 304 doesn't count against the rate limit.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future::Either;
use futures::stream::{self, StreamExt};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, ETAG, HeaderMap, IF_NONE_MATCH, LINK, USER_AGENT};
use serde::Deserialize;
use serde_json::Value;

use crate::model::{
    AccountKind, GhJob, GhRunner, JobPullRequest, JobScan, JobScanIssue, PRIORITY_LABEL, RateLimit, RepoScope,
};
use crate::sync::MutexExt;

pub const API_VERSION: &str = "2026-03-10";
/// Bounds a repository list read, at 100 repositories a page.
const MAX_REPO_LIST_PAGES: usize = 50;
const CONCURRENCY: usize = 4;
// Bound each collection so a busy repository cannot monopolize a poll cycle.
const MAX_RUN_PAGES: usize = 4;
const MAX_JOB_PAGES: usize = 10;
const MAX_PULL_PAGES: usize = 3;
const MAX_RUNNER_PAGES: usize = 20;
/// Repository runner lists are short; each repository is one or two pages.
const MAX_REPO_RUNNER_PAGES: usize = 5;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Conditional responses kept per client. Job pages are keyed by run, so old runs must age out.
const MAX_CACHED_PAGES: usize = 512;

#[derive(Debug, Clone)]
struct ApiPage {
    body: Value,
    has_next: bool,
}

/// Recently fetched pages by URL, for conditional requests; the least recently used page goes first.
#[derive(Debug, Default)]
struct EtagCache {
    pages: HashMap<String, (String, ApiPage)>,
    order: VecDeque<String>,
}

impl EtagCache {
    fn get(&mut self, url: &str) -> Option<(String, ApiPage)> {
        let page = self.pages.get(url).cloned()?;
        self.touch(url);
        Some(page)
    }

    fn insert(&mut self, url: String, etag: String, page: ApiPage) {
        if self.pages.insert(url.clone(), (etag, page)).is_some() {
            self.touch(&url);
            return;
        }
        self.order.push_back(url);
        while self.order.len() > MAX_CACHED_PAGES {
            if let Some(oldest) = self.order.pop_front() {
                self.pages.remove(&oldest);
            }
        }
    }

    fn touch(&mut self, url: &str) {
        if let Some(index) = self.order.iter().position(|u| u == url)
            && let Some(url) = self.order.remove(index)
        {
            self.order.push_back(url);
        }
    }
}

struct Collection<T> {
    items: Vec<T>,
    truncated: bool,
}

#[derive(Debug, thiserror::Error, Clone, PartialEq)]
pub enum GithubError {
    #[error("GitHub rejected the token (401). It may be expired or revoked. Replace it in Settings ▸ GitHub.")]
    Unauthorized,
    #[error("GitHub refused access (403): {0}")]
    Forbidden(String),
    #[error("Not found (404): {0}")]
    NotFound(String),
    #[error("GitHub rate limit reached; resets {0}")]
    RateLimited(String),
    #[error("GitHub returned {0}: {1}")]
    Http(u16, String),
    #[error("Network error: {0}")]
    Network(String),
    #[error("Unexpected response: {0}")]
    Decode(String),
    #[error("GitHub runner listing is incomplete: {0}")]
    Incomplete(String),
}

pub struct GithubClient {
    http: reqwest::Client,
    api_base: String,
    token: String,
    cache: Mutex<EtagCache>,
    rate: Mutex<Option<RateLimit>>,
    /// `owner/repo` → whether GitHub reported it archived, and when. See [`ARCHIVED_FOR`].
    archived: Mutex<HashMap<String, (bool, std::time::Instant)>>,
    /// `owner/repo` → whether GitHub reported at least one Actions workflow, and when.
    has_workflows: Mutex<HashMap<String, (bool, std::time::Instant)>>,
}

/// How long a repository's archived answer is reused. A repository is archived rarely, and reading
/// it on every poll would double the requests and crowd runner pages out of the ETag cache.
const ARCHIVED_FOR: Duration = Duration::from_secs(60 * 60);

/// How long a poll waits for a repository's archived answer. A slower answer counts as not
/// archived, so it never holds up the runner or job read beside it.
const ARCHIVED_WAIT: Duration = Duration::from_secs(3);

/// How long a repository's workflow presence (`total_count > 0`) is reused before re-checking.
const WORKFLOWS_FOR: Duration = Duration::from_secs(60 * 60);

/// How long a poll waits for a repository's workflow count before falling through to run reads.
const WORKFLOWS_WAIT: Duration = Duration::from_secs(3);

/// The token is never shown.
impl std::fmt::Debug for GithubClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubClient")
            .field("api_base", &self.api_base)
            .finish_non_exhaustive()
    }
}

impl GithubClient {
    pub fn new(api_base: &str, token: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .build()
                .expect("http client"),
            api_base: api_base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            cache: Mutex::new(EtagCache::default()),
            rate: Mutex::new(None),
            archived: Mutex::new(HashMap::new()),
            has_workflows: Mutex::new(HashMap::new()),
        }
    }

    pub fn rate_limit(&self) -> Option<RateLimit> {
        self.rate.locked().clone()
    }

    async fn get(&self, path_and_query: &str) -> Result<ApiPage, GithubError> {
        let url = format!("{}{}", self.api_base, path_and_query);
        let cached = self.cache.locked().get(&url);
        let mut req = self
            .http
            .get(&url)
            .header(ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION)
            .header(USER_AGENT, "runner-dashboard")
            .bearer_auth(&self.token);
        if let Some((etag, _)) = &cached {
            req = req.header(IF_NONE_MATCH, etag);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| GithubError::Network(e.without_url().to_string()))?;
        self.record_rate(resp.headers());
        let status = resp.status();

        if status == StatusCode::NOT_MODIFIED
            && let Some((_, body)) = cached
        {
            return Ok(body);
        }
        if !status.is_success() {
            return Err(self.error_from(resp).await);
        }
        let etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let has_next = resp.headers().get_all(LINK).iter().any(|header| {
            header.to_str().is_ok_and(|value| {
                value.split(',').any(|link| {
                    link.split(';').skip(1).any(|parameter| {
                        parameter
                            .trim()
                            .strip_prefix("rel=")
                            .is_some_and(|rel| rel.trim_matches('"').split_whitespace().any(|name| name == "next"))
                    })
                })
            })
        });
        let body: Value = resp.json().await.map_err(|e| GithubError::Decode(e.to_string()))?;
        let body = ApiPage { body, has_next };
        if let Some(etag) = etag {
            self.cache.locked().insert(url, etag, body.clone());
        }
        Ok(body)
    }

    async fn error_from(&self, resp: reqwest::Response) -> GithubError {
        let status = resp.status();
        let remaining_zero = resp
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            == Some("0");
        let body = resp.text().await.unwrap_or_default();
        let msg = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_string))
            .unwrap_or(body);
        match status.as_u16() {
            401 => GithubError::Unauthorized,
            403 | 429 if remaining_zero => GithubError::RateLimited(
                self.rate_limit()
                    .and_then(|r| r.resets_at)
                    .map(|t| t.format("%H:%M UTC").to_string())
                    .unwrap_or_else(|| "soon".into()),
            ),
            403 => GithubError::Forbidden(msg),
            404 => GithubError::NotFound(msg),
            code => GithubError::Http(code, msg),
        }
    }

    /// One write request. Writes are never cached and never retried here.
    async fn write(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<(), GithubError> {
        let mut req = self
            .http
            .request(method, format!("{}{}", self.api_base, path))
            .header(ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION)
            .header(USER_AGENT, "runner-dashboard")
            .bearer_auth(&self.token);
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| GithubError::Network(e.without_url().to_string()))?;
        self.record_rate(resp.headers());
        if resp.status().is_success() {
            return Ok(());
        }
        Err(self.error_from(resp).await)
    }

    /// Adds or removes [`PRIORITY_LABEL`] on a pull request in `owner/repo`. This is Fleet's only
    /// GitHub write. Adding creates the label in the repository when GitHub says it is missing.
    /// Removing a label the pull request doesn't carry succeeds, so a repeat converges.
    pub async fn set_priority_label(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
        prioritized: bool,
    ) -> Result<(), GithubError> {
        let labels = format!("/repos/{owner}/{repo}/issues/{number}/labels");
        let result = if prioritized {
            let add = || {
                self.write(
                    reqwest::Method::POST,
                    &labels,
                    Some(serde_json::json!({ "labels": [PRIORITY_LABEL] })),
                )
            };
            match add().await {
                Err(GithubError::Http(422, _)) => {
                    self.create_priority_label(owner, repo).await?;
                    add().await
                }
                other => other,
            }
        } else {
            match self
                .write(reqwest::Method::DELETE, &format!("{labels}/{PRIORITY_LABEL}"), None)
                .await
            {
                Err(GithubError::NotFound(msg)) if msg == "Label does not exist" => Ok(()),
                other => other,
            }
        };
        result.map_err(|e| hint_label_permission(e, owner, repo))
    }

    /// Whether pull request `number` is open now and comes from `owner/repo` itself, read from GitHub.
    pub async fn is_open_pull_from_repo(&self, owner: &str, repo: &str, number: u64) -> Result<bool, GithubError> {
        #[derive(Deserialize)]
        struct Pull {
            state: String,
            head: RawPullHead,
        }
        let page = self.get(&format!("/repos/{owner}/{repo}/pulls/{number}")).await?;
        let pull: Pull = decode(page.body)?;
        let full = format!("{owner}/{repo}");
        Ok(pull.state == "open"
            && pull
                .head
                .repo
                .as_ref()
                .is_some_and(|r| r.full_name.eq_ignore_ascii_case(&full)))
    }

    async fn create_priority_label(&self, owner: &str, repo: &str) -> Result<(), GithubError> {
        let created = self
            .write(
                reqwest::Method::POST,
                &format!("/repos/{owner}/{repo}/labels"),
                Some(serde_json::json!({
                    "name": PRIORITY_LABEL,
                    "color": "d93f0b",
                    "description": "runner-up runs these jobs ahead of other repositories' jobs on the shared pools.",
                })),
            )
            .await;
        match created {
            // Another client made it first.
            Err(GithubError::Http(422, _)) | Ok(()) => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn record_rate(&self, headers: &HeaderMap) {
        let num = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<i64>().ok())
        };
        let count = |name: &str| num(name).and_then(|v| u32::try_from(v).ok());
        if let (Some(limit), Some(remaining)) = (count("x-ratelimit-limit"), count("x-ratelimit-remaining")) {
            *self.rate.locked() = Some(RateLimit {
                limit,
                remaining,
                resets_at: num("x-ratelimit-reset").and_then(|t| DateTime::from_timestamp(t, 0)),
            });
        }
    }

    async fn collection<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        field: &str,
        per_page: usize,
        max_pages: usize,
    ) -> Result<Collection<T>, GithubError> {
        let mut items = Vec::new();
        let separator = if path.contains('?') { '&' } else { '?' };
        for page in 1..=max_pages {
            let response = self
                .get(&format!("{path}{separator}per_page={per_page}&page={page}"))
                .await?;
            let total = response.body["total_count"].as_u64();
            let batch: Vec<T> = decode(response.body[field].clone())?;
            let count = batch.len();
            items.extend(batch);
            let more = response.has_next || total.map_or(count == per_page, |total| (items.len() as u64) < total);
            if !more {
                return Ok(Collection {
                    items,
                    truncated: false,
                });
            }
            // An empty page after an advertised next link is incomplete. Without a next link,
            // GitHub reached the real end of a filtered collection (e.g. `jobs?filter=latest`
            // where `total_count` still counts earlier attempts).
            if count == 0 {
                return Ok(Collection {
                    items,
                    truncated: response.has_next,
                });
            }
        }
        Ok(Collection { items, truncated: true })
    }

    pub async fn org_runners(&self, org: &str) -> Result<Vec<GhRunner>, GithubError> {
        let runners = self
            .collection::<RawRunner>(
                &format!("/orgs/{org}/actions/runners"),
                "runners",
                100,
                MAX_RUNNER_PAGES,
            )
            .await
            .map_err(|e| hint_runner_permission(e, org))?;
        if runners.truncated {
            return Err(GithubError::Incomplete(format!(
                "Couldn't read all of {org}'s runners within {MAX_RUNNER_PAGES} pages."
            )));
        }
        Ok(runners.items.into_iter().map(RawRunner::into_model).collect())
    }

    /// An organization's repositories, most recently pushed first.
    pub async fn recent_repos(&self, org: &str, max: usize) -> Result<Vec<String>, GithubError> {
        self.repo_names(&format!("/orgs/{org}/repos?sort=pushed&direction=desc"), None, max)
            .await
    }

    /// The personal account's own repositories, most recently pushed first.
    /// `/users/{login}/repos` lists only public ones, so this reads the signed-in
    /// user's repositories and keeps those `owner` owns.
    pub async fn user_repos(&self, owner: &str, max: usize) -> Result<Vec<String>, GithubError> {
        self.repo_names(
            "/user/repos?affiliation=owner&sort=pushed&direction=desc",
            Some(owner),
            max,
        )
        .await
    }

    /// Up to `max` unarchived repository names from a repository list, page by page.
    async fn repo_names(&self, path: &str, owner: Option<&str>, max: usize) -> Result<Vec<String>, GithubError> {
        #[derive(Deserialize)]
        struct Owner {
            login: String,
        }
        #[derive(Deserialize)]
        struct Repo {
            name: String,
            owner: Option<Owner>,
            #[serde(default)]
            archived: bool,
        }
        let per_page = max.clamp(1, 100);
        let mut names = Vec::new();
        for page in 1..=MAX_REPO_LIST_PAGES {
            if names.len() >= max {
                break;
            }
            let v = self.get(&format!("{path}&per_page={per_page}&page={page}")).await?;
            let repos: Vec<Repo> = decode(v.body)?;
            let count = repos.len();
            names.extend(
                repos
                    .into_iter()
                    .filter(|r| !r.archived)
                    .filter(|r| {
                        owner.is_none_or(|owner| r.owner.as_ref().is_some_and(|o| o.login.eq_ignore_ascii_case(owner)))
                    })
                    .map(|r| r.name),
            );
            if !v.has_next && count < per_page {
                break;
            }
        }
        names.truncate(max);
        Ok(names)
    }

    /// Recently pushed repositories of an organization or a personal account.
    async fn account_repos(&self, owner: &str, kind: AccountKind, max: usize) -> Result<Vec<String>, GithubError> {
        match kind {
            AccountKind::Organization => self.recent_repos(owner, max).await,
            AccountKind::User => self.user_repos(owner, max).await,
        }
    }

    /// Whether `login` is an organization or a personal account. Anything but a
    /// clear `User` answer keeps organization mode.
    pub async fn account_kind(&self, login: &str) -> AccountKind {
        match self.get(&format!("/users/{login}")).await {
            Ok(page) if page.body["type"].as_str() == Some("User") => AccountKind::User,
            _ => AccountKind::Organization,
        }
    }

    /// Runners for an organization, or for each repository of a personal account in scope.
    pub async fn runners(
        &self,
        owner: &str,
        kind: AccountKind,
        scope: &RepoScope,
    ) -> Result<Vec<GhRunner>, GithubError> {
        match kind {
            AccountKind::Organization => self.org_runners(owner).await,
            AccountKind::User => self.user_runners(owner, scope).await,
        }
    }

    /// Whether GitHub reports `owner/repo` as archived. A listed repository can be archived after
    /// it was listed. An answer is reused for [`ARCHIVED_FOR`]. A read that fails or takes longer
    /// than [`ARCHIVED_WAIT`] says nothing and is not kept, so the repository is read as before and
    /// that read reports its own error.
    async fn archived(&self, owner: &str, repo: &str) -> bool {
        let key = format!("{owner}/{repo}").to_lowercase();
        if let Some((archived, at)) = self.archived.locked().get(&key)
            && at.elapsed() < ARCHIVED_FOR
        {
            return *archived;
        }
        let Ok(Ok(page)) = tokio::time::timeout(ARCHIVED_WAIT, self.get(&format!("/repos/{owner}/{repo}"))).await
        else {
            return false;
        };
        let archived = page.body["archived"].as_bool() == Some(true);
        self.archived
            .locked()
            .insert(key, (archived, std::time::Instant::now()));
        archived
    }

    /// The archived answer the job scan last read for `owner/repo`, whatever its age. A repository
    /// the scan hasn't read yet counts as not archived.
    fn known_archived(&self, owner: &str, repo: &str) -> bool {
        self.archived
            .locked()
            .get(&format!("{owner}/{repo}").to_lowercase())
            .is_some_and(|(archived, _)| *archived)
    }

    /// True only when a fresh cached check proved `owner/repo` has zero Actions workflows.
    fn known_without_workflows(&self, owner: &str, repo: &str) -> bool {
        let key = format!("{owner}/{repo}").to_lowercase();
        self.has_workflows
            .locked()
            .get(&key)
            .is_some_and(|(has, at)| !*has && at.elapsed() < WORKFLOWS_FOR)
    }

    /// Checks whether `owner/repo` has zero GitHub Actions workflows, caching the result for
    /// [`WORKFLOWS_FOR`]. Failures or timeouts return `false` without caching so normal run reads
    /// still report real access errors.
    async fn has_no_workflows(&self, owner: &str, repo: &str) -> bool {
        let key = format!("{owner}/{repo}").to_lowercase();
        if let Some((has, at)) = self.has_workflows.locked().get(&key)
            && at.elapsed() < WORKFLOWS_FOR
        {
            return !*has;
        }
        let Ok(Ok(page)) = tokio::time::timeout(
            WORKFLOWS_WAIT,
            self.get(&format!("/repos/{owner}/{repo}/actions/workflows?per_page=1")),
        )
        .await
        else {
            return false;
        };
        let Some(total) = page.body["total_count"].as_u64() else {
            return false;
        };
        let has = total > 0;
        self.has_workflows
            .locked()
            .insert(key, (has, std::time::Instant::now()));
        !has
    }

    fn record_has_workflows(&self, owner: &str, repo: &str) {
        self.has_workflows.locked().insert(
            format!("{owner}/{repo}").to_lowercase(),
            (true, std::time::Instant::now()),
        );
    }

    async fn repo_runners(&self, owner: &str, repo: &str) -> Result<Vec<GhRunner>, GithubError> {
        let runners = self
            .collection::<RawRunner>(
                &format!("/repos/{owner}/{repo}/actions/runners"),
                "runners",
                100,
                MAX_REPO_RUNNER_PAGES,
            )
            .await?;
        if runners.truncated {
            return Err(GithubError::Incomplete(format!(
                "Couldn't read all of {owner}/{repo}'s runners within {MAX_REPO_RUNNER_PAGES} pages."
            )));
        }
        let repository = format!("{owner}/{repo}");
        Ok(runners
            .items
            .into_iter()
            .map(|raw| GhRunner {
                repository: Some(repository.clone()),
                ..raw.into_model()
            })
            .collect())
    }

    /// A personal account's runners, read per repository. The scope's list is used
    /// when it names repositories; otherwise the account's own repositories are read.
    pub async fn user_runners(&self, owner: &str, scope: &RepoScope) -> Result<Vec<GhRunner>, GithubError> {
        let repos = match scope {
            RepoScope::Selected { repos } => repos.clone(),
            RepoScope::Recent { max_repos } => self.user_repos(owner, *max_repos as usize).await?,
            RepoScope::None => self.user_repos(owner, usize::MAX).await?,
        };
        self.listed_repo_runners(owner, &repos).await
    }

    /// The runners registered to each of `owner`'s `repos`, read one repository at a
    /// time. This works for an organization too, and never calls an `/orgs` endpoint.
    /// A repository the job scan found archived is skipped: its runners take no jobs, so they are
    /// not fleet runners.
    /// A repository that can't be read fails the whole refresh, so a partial list
    /// never looks complete. The error names each repository that failed. A
    /// repository listed twice (names are case-insensitive) is read once.
    pub async fn listed_repo_runners(&self, owner: &str, repos: &[String]) -> Result<Vec<GhRunner>, GithubError> {
        let repos = unique_repos(repos);
        let results: Vec<(String, Result<Vec<GhRunner>, GithubError>)> = stream::iter(repos.iter().cloned())
            .map(|repo| async move {
                // The job scan reads whether a repository is archived. The runner read only uses
                // that answer, so it never waits on a metadata request.
                let result = if self.known_archived(owner, &repo) {
                    Ok(Vec::new())
                } else {
                    self.repo_runners(owner, &repo).await
                };
                (repo, result)
            })
            .buffer_unordered(CONCURRENCY)
            .collect()
            .await;
        let mut runners: Vec<GhRunner> = Vec::new();
        let mut failed: Vec<(String, GithubError)> = Vec::new();
        for (repo, result) in results {
            match result {
                Ok(batch) => {
                    runners.extend(batch);
                }
                Err(e @ (GithubError::NotFound(_) | GithubError::Forbidden(_))) => failed.push((repo, e)),
                Err(e) => return Err(e),
            }
        }
        if !failed.is_empty() {
            failed.sort_by(|a, b| a.0.cmp(&b.0));
            if failed.len() == repos.len() {
                let (_, e) = failed.swap_remove(0);
                return Err(hint_repo_runner_permission(e, owner));
            }
            let reasons: Vec<String> = failed.iter().map(|(repo, e)| format!("{owner}/{repo}: {e}")).collect();
            return Err(GithubError::Incomplete(format!(
                "Read runners in {} of {} repositories. {}. Listing runners needs the repository permission \"Administration: read\" (classic tokens: repo) on each one.",
                repos.len() - failed.len(),
                repos.len(),
                reasons.join("; ")
            )));
        }
        runners.sort_by(|a, b| (a.id, &a.repository).cmp(&(b.id, &b.repository)));
        Ok(runners)
    }

    async fn runs(&self, org: &str, repo: &str, status: &str) -> Result<Collection<RawRun>, GithubError> {
        self.collection::<RawRun>(
            &format!("/repos/{org}/{repo}/actions/runs?status={status}"),
            "workflow_runs",
            50,
            MAX_RUN_PAGES,
        )
        .await
    }

    /// A repository's open pull requests. More than fit in [`MAX_PULL_PAGES`] is an error,
    /// so a missing pull request never reads as "not from a pull request".
    async fn open_pulls(&self, org: &str, repo: &str) -> Result<Vec<RawPull>, GithubError> {
        let mut pulls = Vec::new();
        for page in 1..=MAX_PULL_PAGES {
            let v = self
                .get(&format!(
                    "/repos/{org}/{repo}/pulls?state=open&per_page=100&page={page}"
                ))
                .await?;
            let batch: Vec<RawPull> = decode(v.body)?;
            pulls.extend(batch);
            if !v.has_next {
                return Ok(pulls);
            }
        }
        Err(GithubError::Incomplete(format!(
            "It has more than {} of them.",
            MAX_PULL_PAGES * 100
        )))
    }

    async fn run_jobs(&self, org: &str, repo: &str, run_id: u64) -> Result<Collection<GhJob>, GithubError> {
        let jobs = self
            .collection::<RawJob>(
                &format!("/repos/{org}/{repo}/actions/runs/{run_id}/jobs?filter=latest"),
                "jobs",
                100,
                MAX_JOB_PAGES,
            )
            .await?;
        let full = format!("{org}/{repo}");
        Ok(Collection {
            items: jobs.items.into_iter().map(|j| j.into_model(&full)).collect(),
            truncated: jobs.truncated,
        })
    }

    /// Queued and in-progress jobs across an organization's repos in scope.
    pub async fn scan_jobs(&self, org: &str, scope: &RepoScope) -> Result<JobScan, GithubError> {
        self.scan_account_jobs(org, AccountKind::Organization, scope).await
    }

    /// Queued and in-progress jobs across the repos in scope, for either kind of account.
    pub async fn scan_account_jobs(
        &self,
        org: &str,
        kind: AccountKind,
        scope: &RepoScope,
    ) -> Result<JobScan, GithubError> {
        self.scan_jobs_with(org, kind, scope, &[]).await
    }

    /// [`Self::scan_account_jobs`], and the jobs of the `served` repositories outside the scope.
    pub async fn scan_jobs_with(
        &self,
        org: &str,
        kind: AccountKind,
        scope: &RepoScope,
        served: &[String],
    ) -> Result<JobScan, GithubError> {
        enum SkipReason {
            None,
            Archived,
            NoWorkflows,
        }
        enum RepoScan {
            SkippedNoWorkflows(String),
            Scanned {
                repo: String,
                jobs: Vec<GhJob>,
                issue: Option<JobScanIssue>,
            },
        }

        let started_at = chrono::Utc::now();
        // A listed repository can be archived. Account lists leave archived ones out already.
        let listed = matches!(scope, RepoScope::Selected { .. });
        let repos = match scope {
            RepoScope::None => return Ok(JobScan::default()),
            RepoScope::Selected { repos } => repos.clone(),
            RepoScope::Recent { max_repos } => self.account_repos(org, kind, *max_repos as usize).await?,
        };
        let repos = unique_repos(&[&repos, served].concat());

        let results: Vec<(String, Result<RepoScan, GithubError>)> = stream::iter(repos.iter().cloned())
            .map(|repo| async move {
                if self.known_without_workflows(org, &repo) {
                    return (repo.clone(), Ok(RepoScan::SkippedNoWorkflows(repo)));
                }
                // Check archived (when listed) and workflow presence beside the run reads so a
                // repository still costs one round trip. An archived or workflow-less answer drops
                // the run reads immediately.
                let runs = {
                    let skip = std::pin::pin!(async {
                        if listed && self.archived(org, &repo).await {
                            return SkipReason::Archived;
                        }
                        if self.has_no_workflows(org, &repo).await {
                            return SkipReason::NoWorkflows;
                        }
                        SkipReason::None
                    });
                    let runs = std::pin::pin!(async {
                        futures::try_join!(self.runs(org, &repo, "in_progress"), self.runs(org, &repo, "queued"))
                    });
                    match futures::future::select(skip, runs).await {
                        Either::Left((SkipReason::Archived, _)) => Ok(None),
                        Either::Left((SkipReason::NoWorkflows, _)) => Err(SkipReason::NoWorkflows),
                        Either::Left((SkipReason::None, runs)) => Ok(Some(runs.await)),
                        Either::Right((runs, skip)) => match runs {
                            Err(e) => Ok(Some(Err(e))),
                            Ok((active, queued)) => {
                                if !active.items.is_empty() || !queued.items.is_empty() {
                                    self.record_has_workflows(org, &repo);
                                    Ok(Some(Ok((active, queued))))
                                } else {
                                    match skip.await {
                                        SkipReason::Archived => Ok(None),
                                        SkipReason::NoWorkflows => Err(SkipReason::NoWorkflows),
                                        SkipReason::None => Ok(Some(Ok((active, queued)))),
                                    }
                                }
                            }
                        },
                    }
                };
                let runs = match runs {
                    Err(SkipReason::NoWorkflows) => {
                        return (repo.clone(), Ok(RepoScan::SkippedNoWorkflows(repo)));
                    }
                    Err(_) | Ok(None) => {
                        return (
                            repo.clone(),
                            Ok(RepoScan::Scanned {
                                repo,
                                jobs: Vec::new(),
                                issue: None,
                            }),
                        );
                    }
                    Ok(Some(runs)) => runs,
                };
                let (active, queued) = match runs {
                    Ok(pair) => pair,
                    Err(e) => return (repo, Err(e)),
                };
                let mut issue_reason: Option<String> = if active.truncated || queued.truncated {
                    Some(format!(
                        "More than {} active or queued workflow runs",
                        MAX_RUN_PAGES * 50
                    ))
                } else {
                    None
                };
                let mut runs = active.items;
                runs.extend(queued.items);
                runs.sort_unstable_by_key(|r| r.id);
                runs.dedup_by_key(|r| r.id);
                let mut jobs = Vec::new();
                for run in &runs {
                    let batch = match self.run_jobs(org, &repo, run.id).await {
                        Ok(batch) => batch,
                        Err(e) => return (repo, Err(e)),
                    };
                    if batch.truncated && issue_reason.is_none() {
                        issue_reason = Some(format!("A workflow run has more than {} jobs", MAX_JOB_PAGES * 100));
                    }
                    jobs.extend(
                        batch
                            .items
                            .into_iter()
                            .filter(|j| j.status == "queued" || j.status == "in_progress"),
                    );
                }
                if !jobs.is_empty() {
                    let pulls = self
                        .open_pulls(org, &repo)
                        .await
                        .map_err(|e| pull_read_reason(e, org, &repo));
                    for job in &mut jobs {
                        let run = runs.iter().find(|r| r.id == job.run_id);
                        job.pull_request = job_pull_request(job, run, &pulls);
                    }
                }
                let issue = issue_reason.map(|reason| JobScanIssue {
                    repo: format!("{org}/{repo}"),
                    reason,
                });
                (repo.clone(), Ok(RepoScan::Scanned { repo, jobs, issue }))
            })
            .buffer_unordered(CONCURRENCY)
            .collect()
            .await;

        let mut repos_scanned = Vec::new();
        let mut repos_without_workflows = Vec::new();
        let mut issues = Vec::new();
        let mut jobs = Vec::new();
        let mut first_err = None;
        for (repo, r) in results {
            match r {
                Ok(RepoScan::SkippedNoWorkflows(name)) => {
                    repos_without_workflows.push(name);
                }
                Ok(RepoScan::Scanned {
                    repo: name,
                    jobs: batch,
                    issue,
                }) => {
                    repos_scanned.push(name);
                    if let Some(issue) = issue {
                        issues.push(issue);
                    }
                    jobs.extend(batch);
                }
                // A repo we can't read (e.g. token not granted to it or Actions disabled) shouldn't
                // hide the others; record the exact repository and reason instead.
                Err(GithubError::Forbidden(msg)) => {
                    repos_scanned.push(repo.clone());
                    issues.push(JobScanIssue {
                        repo: format!("{org}/{repo}"),
                        reason: format!("No access (403): {msg}"),
                    });
                }
                Err(GithubError::NotFound(msg)) => {
                    repos_scanned.push(repo.clone());
                    issues.push(JobScanIssue {
                        repo: format!("{org}/{repo}"),
                        reason: format!("Not found or Actions disabled (404): {msg}"),
                    });
                }
                Err(e) => first_err = first_err.or(Some(e)),
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        // Keep the repository order from the scope list for deterministic snapshots/tests.
        let order: HashMap<&str, usize> = repos.iter().enumerate().map(|(i, r)| (r.as_str(), i)).collect();
        repos_scanned.sort_by_key(|r| order.get(r.as_str()).copied().unwrap_or(usize::MAX));
        repos_without_workflows.sort();
        issues.sort_by(|a, b| a.repo.cmp(&b.repo));
        jobs.sort_by_key(|j| j.id);
        let truncated = !issues.is_empty();
        Ok(JobScan {
            started_at,
            repos_scanned,
            repos_without_workflows,
            truncated,
            issues,
            jobs,
        })
    }
}

fn hint_runner_permission(e: GithubError, org: &str) -> GithubError {
    match e {
        GithubError::Forbidden(msg) | GithubError::NotFound(msg) => GithubError::Forbidden(format!(
            "{msg}. Listing {org}'s runners needs a fine-grained token with the organization permission \"Self-hosted runners: read\" (classic tokens: admin:org), from an org owner."
        )),
        other => other,
    }
}

/// `repos` with repeats removed. GitHub repository names are case-insensitive,
/// and a saved scope can list one twice, which would read it twice.
fn unique_repos(repos: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    repos
        .iter()
        .filter(|repo| seen.insert(repo.to_lowercase()))
        .cloned()
        .collect()
}

fn hint_repo_runner_permission(e: GithubError, owner: &str) -> GithubError {
    match e {
        GithubError::Forbidden(msg) | GithubError::NotFound(msg) => GithubError::Forbidden(format!(
            "{msg}. Listing runners in {owner}'s repositories needs a fine-grained token with the repository permission \"Administration: read\" (classic tokens: repo)."
        )),
        other => other,
    }
}

fn hint_label_permission(e: GithubError, owner: &str, repo: &str) -> GithubError {
    match e {
        GithubError::Forbidden(msg) | GithubError::NotFound(msg) => GithubError::Forbidden(format!(
            "{msg}. Changing labels on {owner}/{repo}'s pull requests needs a fine-grained token with the repository permission \"Pull requests: write\" (classic tokens and gh logins: `repo`)."
        )),
        other => other,
    }
}

fn pull_read_reason(e: GithubError, owner: &str, repo: &str) -> String {
    match e {
        GithubError::Forbidden(_) | GithubError::NotFound(_) => format!(
            "Couldn't read {owner}/{repo}'s open pull requests: {e}. Reading them needs the repository permission \"Pull requests: read\"."
        ),
        GithubError::Incomplete(msg) => format!("Couldn't read all of {owner}/{repo}'s open pull requests. {msg}"),
        e => format!("Couldn't read {owner}/{repo}'s open pull requests: {e}"),
    }
}

/// The one open pull request from the job's own repository that a job's run belongs to: one GitHub
/// linked to the run, or, when GitHub linked none, the one whose branch the run ran on in the job's
/// own repository. runner-up's `label:` rule ignores forks, so a fork's pull request or run never matches.
fn job_pull_request(job: &GhJob, run: Option<&RawRun>, pulls: &Result<Vec<RawPull>, String>) -> JobPullRequest {
    let pulls = match pulls {
        Ok(pulls) => pulls,
        Err(reason) => return JobPullRequest::Unknown { reason: reason.clone() },
    };
    let same_repo = |p: &&RawPull| {
        p.head
            .repo
            .as_ref()
            .is_some_and(|r| r.full_name.eq_ignore_ascii_case(&job.repo))
    };
    let Some(run) = run else {
        return JobPullRequest::None;
    };
    let linked = run.linked();
    let mut matches: Vec<&RawPull> = if linked.is_empty() {
        pulls
            .iter()
            .filter(same_repo)
            .filter(|p| run.ran_in(&job.repo) && job.head_branch.as_deref() == Some(p.head.ref_name.as_str()))
            .collect()
    } else {
        pulls
            .iter()
            .filter(same_repo)
            .filter(|p| linked.iter().any(|l| l.number == p.number))
            .collect()
    };
    // With two candidates Fleet can't tell which one runner-up ranks the job by, so it offers neither.
    let only = matches.pop().filter(|_| matches.is_empty());
    match only {
        Some(p) => JobPullRequest::Open {
            number: p.number,
            prioritized: p.labels.iter().any(|l| l.name == PRIORITY_LABEL),
        },
        None => JobPullRequest::None,
    }
}

fn decode<T: for<'de> Deserialize<'de>>(v: Value) -> Result<T, GithubError> {
    serde_json::from_value(v).map_err(|e| GithubError::Decode(e.to_string()))
}

#[derive(Deserialize)]
struct RawRunner {
    id: u64,
    name: String,
    #[serde(default)]
    os: String,
    status: String,
    busy: bool,
    #[serde(default)]
    labels: Vec<RawLabel>,
    ephemeral: Option<bool>,
    version: Option<String>,
    runner_group_id: Option<u64>,
}

#[derive(Deserialize)]
struct RawLabel {
    name: String,
}

impl RawRunner {
    fn into_model(self) -> GhRunner {
        GhRunner {
            id: self.id,
            name: self.name,
            os: self.os,
            status: self.status,
            busy: self.busy,
            labels: self.labels.into_iter().map(|l| l.name).collect(),
            ephemeral: self.ephemeral,
            version: self.version,
            runner_group_id: self.runner_group_id,
            repository: None,
        }
    }
}

#[derive(Deserialize)]
struct RawRun {
    id: u64,
    /// Pull requests in this repository whose head GitHub matched to the run. GitHub may send null.
    #[serde(default)]
    pull_requests: Option<Vec<RawRunPull>>,
    /// The repository the run's commit came from. A fork's run names the fork.
    head_repository: Option<RawPullRepo>,
}

impl RawRun {
    fn linked(&self) -> &[RawRunPull] {
        self.pull_requests.as_deref().unwrap_or_default()
    }

    fn ran_in(&self, repo: &str) -> bool {
        self.head_repository
            .as_ref()
            .is_some_and(|r| r.full_name.eq_ignore_ascii_case(repo))
    }
}

#[derive(Deserialize)]
struct RawRunPull {
    number: u64,
}

#[derive(Deserialize)]
struct RawPull {
    number: u64,
    head: RawPullHead,
    #[serde(default)]
    labels: Vec<RawLabel>,
}

#[derive(Deserialize)]
struct RawPullHead {
    #[serde(rename = "ref")]
    ref_name: String,
    /// None when the head repository was deleted.
    repo: Option<RawPullRepo>,
}

#[derive(Deserialize)]
struct RawPullRepo {
    full_name: String,
}

#[derive(Deserialize)]
struct RawJob {
    id: u64,
    run_id: u64,
    name: String,
    workflow_name: Option<String>,
    status: String,
    #[serde(default)]
    labels: Vec<String>,
    runner_id: Option<u64>,
    runner_name: Option<String>,
    created_at: Option<DateTime<Utc>>,
    started_at: Option<DateTime<Utc>>,
    html_url: Option<String>,
    head_branch: Option<String>,
}

impl RawJob {
    fn into_model(self, repo: &str) -> GhJob {
        GhJob {
            id: self.id,
            run_id: self.run_id,
            repo: repo.to_string(),
            name: self.name,
            workflow_name: self.workflow_name,
            status: self.status,
            labels: self.labels,
            runner_id: self.runner_id.filter(|id| *id != 0),
            runner_name: self.runner_name.filter(|n| !n.is_empty()),
            created_at: self.created_at,
            started_at: self.started_at,
            html_url: self.html_url,
            head_branch: self.head_branch,
            pull_request: JobPullRequest::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, Query};
    use axum::http::{HeaderMap as AxHeaders, StatusCode as AxStatus};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;

    use crate::test_server::serve;

    fn runner(id: u64, name: &str, busy: bool) -> Value {
        json!({"id": id, "name": name, "os": "macOS", "status": "online", "busy": busy,
               "labels": [{"id": 1, "name": "self-hosted", "type": "read-only"}, {"id": 2, "name": "macOS", "type": "read-only"}],
               "ephemeral": false, "runner_group_id": 1})
    }

    #[tokio::test]
    async fn paginates_runners_and_sends_version_header() {
        let router = Router::new().route(
            "/orgs/{org}/actions/runners",
            get(
                |headers: AxHeaders, Query(q): Query<HashMap<String, String>>| async move {
                    assert_eq!(headers.get("x-github-api-version").unwrap(), API_VERSION);
                    assert_eq!(headers.get("authorization").unwrap(), "Bearer t0k");
                    let page: u64 = q["page"].parse().unwrap();
                    let runners = if page == 1 {
                        (1..=100)
                            .map(|i| runner(i, &format!("r{i}"), false))
                            .collect::<Vec<_>>()
                    } else {
                        vec![runner(101, "r101", true)]
                    };
                    let mut h = AxHeaders::new();
                    h.insert("x-ratelimit-limit", "5000".parse().unwrap());
                    h.insert("x-ratelimit-remaining", "4990".parse().unwrap());
                    (h, Json(json!({"total_count": 101, "runners": runners})))
                },
            ),
        );
        let base = serve(router).await;
        let client = GithubClient::new(&base, "t0k");
        let runners = client.org_runners("acme").await.unwrap();
        assert_eq!(runners.len(), 101);
        assert!(runners[100].busy);
        assert_eq!(runners[0].labels, vec!["self-hosted", "macOS"]);
        assert_eq!(client.rate_limit().unwrap().remaining, 4990);
    }

    #[test]
    fn etag_cache_evicts_the_least_recently_used_page() {
        let page = || ApiPage {
            body: Value::Null,
            has_next: false,
        };
        let mut cache = EtagCache::default();
        for i in 0..MAX_CACHED_PAGES {
            cache.insert(format!("/page/{i}"), format!("\"{i}\""), page());
        }
        assert!(cache.get("/page/0").is_some());
        cache.insert("/page/new".into(), "\"new\"".into(), page());
        assert_eq!(cache.pages.len(), MAX_CACHED_PAGES);
        assert_eq!(cache.order.len(), MAX_CACHED_PAGES);
        assert!(cache.get("/page/0").is_some(), "recently used pages stay");
        assert!(cache.get("/page/1").is_none(), "the least recently used page goes");
        assert!(cache.get("/page/new").is_some());
    }

    #[tokio::test]
    async fn forbidden_runner_list_explains_permission() {
        let router = Router::new().route(
            "/orgs/{org}/actions/runners",
            get(|| async {
                (
                    AxStatus::FORBIDDEN,
                    Json(json!({"message": "Resource not accessible by personal access token"})),
                )
            }),
        );
        let base = serve(router).await;
        let err = GithubClient::new(&base, "t").org_runners("acme").await.unwrap_err();
        let GithubError::Forbidden(msg) = err else {
            panic!("{err:?}")
        };
        assert!(msg.contains("Self-hosted runners: read"));
    }

    #[tokio::test]
    async fn scans_jobs_across_recent_repos() {
        let router = Router::new()
            .route(
                "/orgs/{org}/repos",
                get(|| async {
                    Json(json!([{"name": "web", "archived": false}, {"name": "old", "archived": true}, {"name": "api"}]))
                }),
            )
            .route(
                "/repos/{org}/{repo}/actions/runs",
                get(|Path((_org, repo)): Path<(String, String)>, Query(q): Query<HashMap<String, String>>| async move {
                    let runs = match (repo.as_str(), q["status"].as_str()) {
                        ("web", "in_progress") => json!([{"id": 11}]),
                        ("web", "queued") => json!([{"id": 11}, {"id": 12}]),
                        _ => json!([]),
                    };
                    Json(json!({"total_count": 0, "workflow_runs": runs}))
                }),
            )
            .route(
                "/repos/{org}/{repo}/actions/runs/{run}/jobs",
                get(|Path((_o, _r, run)): Path<(String, String, u64)>| async move {
                    let jobs = if run == 11 {
                        json!([
                            {"id": 111, "run_id": 11, "name": "build", "workflow_name": "CI", "status": "in_progress",
                             "labels": ["self-hosted", "macOS"], "runner_id": 7, "runner_name": "mini",
                             "created_at": "2026-10-03T10:00:00Z", "started_at": "2026-10-03T10:01:00Z"},
                            {"id": 112, "run_id": 11, "name": "lint", "status": "completed", "labels": ["ubuntu-latest"]}
                        ])
                    } else {
                        json!([{"id": 121, "run_id": 12, "name": "test", "status": "queued",
                                "labels": ["self-hosted", "linux"], "runner_id": null, "runner_name": null,
                                "created_at": "2026-10-03T10:02:00Z"}])
                    };
                    Json(json!({"total_count": 0, "jobs": jobs}))
                }),
            );
        let base = serve(router).await;
        let scan = GithubClient::new(&base, "t")
            .scan_jobs("acme", &RepoScope::Recent { max_repos: 10 })
            .await
            .unwrap();
        assert_eq!(scan.repos_scanned, vec!["web", "api"]);
        assert_eq!(scan.jobs.iter().map(|j| j.id).collect::<Vec<_>>(), vec![111, 121]);
        assert_eq!(scan.jobs[0].runner_id, Some(7));
        assert_eq!(scan.jobs[0].repo, "acme/web");
        assert_eq!(scan.jobs[1].runner_id, None);
        assert!(!scan.truncated);
    }

    /// A scan's time is its round trips: the queued read goes out while the running read is
    /// still open, not after it. The running read answers only once the queued one arrived.
    #[tokio::test]
    async fn a_repository_reads_queued_and_running_runs_together() {
        let queued_arrived = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        let router = Router::new()
            .route("/orgs/{org}/repos", get(|| async { Json(json!([{"name": "web"}])) }))
            .route(
                "/repos/{org}/{repo}/actions/runs",
                get({
                    let queued_arrived = queued_arrived.clone();
                    move |Query(q): Query<HashMap<String, String>>| async move {
                        if q["status"] == "queued" {
                            queued_arrived.add_permits(1);
                        } else {
                            let wait = queued_arrived.acquire();
                            if tokio::time::timeout(std::time::Duration::from_secs(2), wait)
                                .await
                                .is_err()
                            {
                                let message = "the queued read waited for the running read";
                                return (AxStatus::UNPROCESSABLE_ENTITY, Json(json!({ "message": message })));
                            }
                        }
                        (AxStatus::OK, Json(json!({"total_count": 0, "workflow_runs": []})))
                    }
                }),
            );
        let base = serve(router).await;
        let scan = GithubClient::new(&base, "t")
            .scan_jobs("acme", &RepoScope::Recent { max_repos: 10 })
            .await;
        assert!(scan.is_ok(), "{scan:?}");
    }

    /// A repository the token can't read fails at once. Its other run read, still waiting,
    /// must not hold the scan's slot.
    #[tokio::test]
    async fn a_failed_run_read_drops_the_repository_s_other_run_read() {
        let router = Router::new()
            .route("/orgs/{org}/repos", get(|| async { Json(json!([{"name": "secret"}])) }))
            .route(
                "/repos/{org}/{repo}/actions/runs",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    if q["status"] == "queued" {
                        std::future::pending::<()>().await;
                    }
                    (AxStatus::NOT_FOUND, Json(json!({"message": "Not Found"})))
                }),
            );
        let base = serve(router).await;
        let scan = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            GithubClient::new(&base, "t").scan_jobs("acme", &RepoScope::Recent { max_repos: 10 }),
        )
        .await
        .expect("the scan waited on the queued read of a repository it can't read")
        .unwrap();
        assert!(scan.truncated && scan.jobs.is_empty());
    }

    /// An archived repository runs nothing, so its run reads, still waiting, are dropped.
    #[tokio::test]
    async fn an_archived_repository_drops_its_run_reads() {
        let router = Router::new()
            .route("/repos/{org}/{repo}", get(|| async { Json(json!({"archived": true})) }))
            .route(
                "/repos/{org}/{repo}/actions/runs",
                get(|| async {
                    std::future::pending::<()>().await;
                    Json(json!({}))
                }),
            );
        let base = serve(router).await;
        let scope = RepoScope::Selected {
            repos: vec!["old".into()],
        };
        let scan = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            GithubClient::new(&base, "t").scan_jobs("acme", &scope),
        )
        .await
        .expect("the scan waited on the run reads of an archived repository")
        .unwrap();
        assert!(scan.jobs.is_empty() && !scan.truncated);
    }

    #[tokio::test]
    async fn personal_account_reads_runners_and_jobs_per_repository() {
        let router = Router::new()
            .route("/users/{login}", get(|| async { Json(json!({"login": "solo", "type": "User"})) }))
            .route(
                "/user/repos",
                get(|| async {
                    Json(json!([
                        {"name": "app", "owner": {"login": "solo"}},
                        {"name": "site", "owner": {"login": "Solo"}},
                        {"name": "old", "owner": {"login": "solo"}, "archived": true},
                        {"name": "theirs", "owner": {"login": "someone-else"}}
                    ]))
                }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runners",
                get(|Path((_owner, repo)): Path<(String, String)>| async move {
                    match repo.as_str() {
                        "app" => (AxStatus::OK, Json(json!({"total_count": 2, "runners": [runner(1, "a", false), runner(2, "app-02", true)]}))),
                        "site" => (AxStatus::OK, Json(json!({"total_count": 1, "runners": [runner(2, "site-2", true)]}))),
                        _ => (AxStatus::NOT_FOUND, Json(json!({"message": "Not Found"}))),
                    }
                }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runs",
                get(|| async { Json(json!({"total_count": 0, "workflow_runs": []})) }),
            )
            .fallback(|| async { (AxStatus::IM_A_TEAPOT, "organization endpoints are not used") });
        let base = serve(router).await;
        let client = GithubClient::new(&base, "t");
        assert_eq!(client.account_kind("solo").await, AccountKind::User);
        let runners = client
            .runners("solo", AccountKind::User, &RepoScope::Recent { max_repos: 10 })
            .await
            .unwrap();
        assert_eq!(
            runners
                .iter()
                .map(|r| (r.id, r.name.as_str(), r.repository.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                (1, "a", Some("solo/app")),
                (2, "app-02", Some("solo/app")),
                (2, "site-2", Some("solo/site")),
            ]
        );
        let scan = client
            .scan_account_jobs("solo", AccountKind::User, &RepoScope::Recent { max_repos: 10 })
            .await
            .unwrap();
        assert_eq!(scan.repos_scanned, vec!["app", "site"]);
    }

    #[tokio::test]
    async fn personal_account_explains_repository_permission() {
        let router = Router::new().route(
            "/repos/{owner}/{repo}/actions/runners",
            get(|| async { (AxStatus::FORBIDDEN, Json(json!({"message": "Must have admin rights"}))) }),
        );
        let base = serve(router).await;
        let scope = RepoScope::Selected {
            repos: vec!["app".into()],
        };
        let err = GithubClient::new(&base, "t")
            .user_runners("solo", &scope)
            .await
            .unwrap_err();
        let GithubError::Forbidden(msg) = err else {
            panic!("{err:?}")
        };
        assert!(msg.contains("Administration: read"));
    }

    #[tokio::test]
    async fn a_repository_listed_twice_is_read_once() {
        let router = Router::new()
            .route(
                "/repos/{owner}/{repo}/actions/runners",
                get(|Path((_owner, repo)): Path<(String, String)>| async move {
                    Json(json!({"total_count": 1, "runners": [runner(7, &format!("{repo}-7"), false)]}))
                }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runs",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let runs = if q["status"] == "in_progress" {
                        json!([{"id": 1}])
                    } else {
                        json!([])
                    };
                    Json(json!({"total_count": 0, "workflow_runs": runs}))
                }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runs/{run}/jobs",
                get(|| async {
                    Json(
                        json!({"total_count": 1, "jobs": [{"id": 1, "run_id": 1, "name": "build",
                        "status": "in_progress", "labels": ["self-hosted"], "runner_id": 7}]}),
                    )
                }),
            );
        let base = serve(router).await;
        let client = GithubClient::new(&base, "t");
        let scope = RepoScope::Selected {
            repos: vec!["app".into(), "App".into(), "site".into()],
        };
        let runners = client.user_runners("solo", &scope).await.unwrap();
        assert_eq!(
            runners.iter().map(|r| r.repository.as_deref()).collect::<Vec<_>>(),
            vec![Some("solo/app"), Some("solo/site")]
        );
        let scan = client
            .scan_account_jobs("solo", AccountKind::User, &scope)
            .await
            .unwrap();
        assert_eq!(scan.repos_scanned, vec!["app", "site"]);
        assert_eq!(scan.jobs.len(), 2, "one in-progress job per repository, read once");
    }

    #[tokio::test]
    async fn slow_repository_metadata_never_holds_up_a_runner_read() {
        let router = Router::new()
            .route(
                "/repos/{owner}/{repo}/actions/runs",
                get(|| async { Json(json!({"total_count": 0, "workflow_runs": []})) }),
            )
            .route(
                "/repos/{owner}/{repo}",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    Json(json!({"archived": false}))
                }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runners",
                get(|Path((_owner, repo)): Path<(String, String)>| async move {
                    Json(json!({"total_count": 1, "runners": [runner(7, &format!("{repo}-7"), false)]}))
                }),
            );
        let base = serve(router).await;
        let client = GithubClient::new(&base, "t");
        let started = std::time::Instant::now();
        let runners = client.listed_repo_runners("solo", &["app".to_string()]).await.unwrap();
        assert_eq!(runners.len(), 1);
        client
            .scan_account_jobs(
                "solo",
                AccountKind::User,
                &RepoScope::Selected {
                    repos: vec!["app".into()],
                },
            )
            .await
            .unwrap();
        assert!(
            started.elapsed() < REQUEST_TIMEOUT / 2,
            "the runner read and job scan waited {:?} on metadata",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_listed_archived_repository_is_skipped() {
        let metadata_reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = metadata_reads.clone();
        let router = Router::new()
            .route(
                "/repos/{owner}/{repo}",
                get(move |Path((_owner, repo)): Path<(String, String)>| {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async move { Json(json!({"name": repo, "archived": repo == "old"})) }
                }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runners",
                get(|Path((_owner, repo)): Path<(String, String)>| async move {
                    Json(json!({"total_count": 1, "runners": [runner(7, &format!("{repo}-7"), false)]}))
                }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runs",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let runs = if q["status"] == "in_progress" {
                        json!([{"id": 1}])
                    } else {
                        json!([])
                    };
                    Json(json!({"total_count": 0, "workflow_runs": runs}))
                }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runs/{run}/jobs",
                get(|| async {
                    Json(
                        json!({"total_count": 1, "jobs": [{"id": 1, "run_id": 1, "name": "build",
                        "status": "in_progress", "labels": ["self-hosted"], "runner_id": 7}]}),
                    )
                }),
            );
        let base = serve(router).await;
        let client = GithubClient::new(&base, "t");
        let repos = vec!["app".to_string(), "old".to_string()];
        let reads = || metadata_reads.load(std::sync::atomic::Ordering::SeqCst);
        // The runner read never asks for metadata itself.
        client.listed_repo_runners("solo", &repos).await.unwrap();
        assert_eq!(reads(), 0, "the runner read made a metadata request");
        let scan = client
            .scan_account_jobs("solo", AccountKind::User, &RepoScope::Selected { repos: repos.clone() })
            .await
            .unwrap();
        assert_eq!(scan.jobs.len(), 1, "an archived repository is not scanned for jobs");
        assert_eq!(
            scan.repos_scanned,
            vec!["app", "old"],
            "a checked archived repository counts as read"
        );
        // Once the scan has read it, the runner read leaves the archived repository out.
        let runners = client.listed_repo_runners("solo", &repos).await.unwrap();
        assert_eq!(
            runners.iter().map(|r| r.repository.as_deref()).collect::<Vec<_>>(),
            vec![Some("solo/app")],
            "an archived repository's runners are not live fleet runners"
        );
        // The answer is reused, so the next scan reads no metadata again.
        client
            .scan_account_jobs("solo", AccountKind::User, &RepoScope::Selected { repos })
            .await
            .unwrap();
        assert_eq!(reads(), 2, "one metadata read per repository");
    }

    #[tokio::test]
    async fn personal_account_partial_runner_read_is_an_error() {
        let router = Router::new().route(
            "/repos/{owner}/{repo}/actions/runners",
            get(|Path((_owner, repo)): Path<(String, String)>| async move {
                match repo.as_str() {
                    "app" => (
                        AxStatus::OK,
                        Json(json!({"total_count": 1, "runners": [runner(1, "a", false)]})),
                    ),
                    "locked" => (AxStatus::FORBIDDEN, Json(json!({"message": "Must have admin rights"}))),
                    _ => (AxStatus::NOT_FOUND, Json(json!({"message": "Not Found"}))),
                }
            }),
        );
        let base = serve(router).await;
        let scope = RepoScope::Selected {
            repos: vec!["app".into(), "locked".into(), "gone".into()],
        };
        let err = GithubClient::new(&base, "t")
            .user_runners("solo", &scope)
            .await
            .unwrap_err();
        let GithubError::Incomplete(msg) = err else {
            panic!("{err:?}")
        };
        assert!(msg.contains("1 of 3 repositories"), "{msg}");
        assert!(msg.contains("solo/locked: GitHub refused access (403)"), "{msg}");
        assert!(msg.contains("solo/gone: Not found (404)"), "{msg}");
    }

    fn pr_scan_router(pulls: Router) -> Router {
        pulls
            .route(
                "/repos/{owner}/{repo}/actions/runs",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let runs = if q["status"] == "queued" {
                        json!([
                            {"id": 1, "pull_requests": [{"number": 5}], "head_repository": {"full_name": "acme/web"}},
                            {"id": 2, "pull_requests": [], "head_repository": {"full_name": "acme/web"}},
                            {"id": 3, "pull_requests": null, "head_repository": {"full_name": "someone/web"}},
                            {"id": 4, "pull_requests": [{"number": 9}], "head_repository": {"full_name": "acme/web"}},
                            {"id": 5, "pull_requests": [], "head_repository": {"full_name": "someone/web"}}
                        ])
                    } else {
                        json!([])
                    };
                    let total = runs.as_array().map_or(0, Vec::len);
                    Json(json!({"total_count": total, "workflow_runs": runs}))
                }),
            )
            .route(
                "/repos/{owner}/{repo}/actions/runs/{run}/jobs",
                get(|Path((_o, _r, run)): Path<(String, String, u64)>| async move {
                    let branch = match run {
                        1 => "feature",
                        2 | 4 | 5 => "branch-only",
                        _ => "forked",
                    };
                    Json(
                        json!({"total_count": 1, "jobs": [{"id": run * 10, "run_id": run, "name": "build",
                        "status": "queued", "labels": ["self-hosted"], "head_branch": branch}]}),
                    )
                }),
            )
    }

    #[tokio::test]
    async fn links_jobs_to_open_pull_requests_by_run_or_branch() {
        let router = pr_scan_router(Router::new().route(
            "/repos/{owner}/{repo}/pulls",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q["state"], "open");
                Json(json!([
                    {"number": 5, "head": {"ref": "feature", "repo": {"full_name": "acme/web"}},
                     "labels": [{"name": "bug"}, {"name": "fleet-priority"}]},
                    {"number": 6, "head": {"ref": "branch-only", "repo": {"full_name": "Acme/Web"}}, "labels": []},
                    {"number": 7, "head": {"ref": "forked", "repo": {"full_name": "someone/web"}}, "labels": []}
                ]))
            }),
        ));
        let base = serve(router).await;
        let scope = RepoScope::Selected {
            repos: vec!["web".into()],
        };
        let scan = GithubClient::new(&base, "t").scan_jobs("acme", &scope).await.unwrap();
        let links: Vec<_> = scan.jobs.iter().map(|j| (j.id, j.pull_request.clone())).collect();
        assert_eq!(
            links,
            vec![
                (
                    10,
                    JobPullRequest::Open {
                        number: 5,
                        prioritized: true
                    }
                ),
                (
                    20,
                    JobPullRequest::Open {
                        number: 6,
                        prioritized: false
                    }
                ),
                (30, JobPullRequest::None),
                (40, JobPullRequest::None),
                (50, JobPullRequest::None),
            ],
            "a fork's run or pull request, or a run linked to a closed pull request, matches no open one"
        );
    }

    #[tokio::test]
    async fn unreadable_pull_requests_keep_jobs_and_mark_their_link_unknown() {
        let router = pr_scan_router(Router::new().route(
            "/repos/{owner}/{repo}/pulls",
            get(|| async {
                (
                    AxStatus::FORBIDDEN,
                    Json(json!({"message": "Resource not accessible by personal access token"})),
                )
            }),
        ));
        let base = serve(router).await;
        let scope = RepoScope::Selected {
            repos: vec!["web".into()],
        };
        let scan = GithubClient::new(&base, "t").scan_jobs("acme", &scope).await.unwrap();
        assert_eq!(scan.jobs.len(), 5);
        assert!(!scan.truncated);
        for job in &scan.jobs {
            let JobPullRequest::Unknown { reason } = &job.pull_request else {
                panic!("{:?}", job.pull_request)
            };
            assert!(reason.contains("acme/web's open pull requests"), "{reason}");
            assert!(reason.contains("Pull requests: read"), "{reason}");
        }
    }

    type Calls = std::sync::Arc<Mutex<Vec<String>>>;

    /// A fake labels API. Adding fails with 422 until the label exists, like a repository without it.
    fn labels_router(calls: Calls, label_exists: bool) -> Router {
        use axum::routing::{delete, post};
        let exists = std::sync::Arc::new(Mutex::new(label_exists));
        let (add_calls, add_exists) = (calls.clone(), exists.clone());
        let (create_calls, del_calls) = (calls.clone(), calls);
        Router::new()
            .route(
                "/repos/{owner}/{repo}/issues/{n}/labels",
                post(
                    move |Path((o, r, n)): Path<(String, String, u64)>, Json(body): Json<Value>| {
                        let (calls, exists) = (add_calls.clone(), add_exists.clone());
                        async move {
                            calls.locked().push(format!("POST {o}/{r}#{n} {}", body["labels"]));
                            if *exists.locked() {
                                (AxStatus::OK, Json(json!([{"name": PRIORITY_LABEL}])))
                            } else {
                                (
                                    AxStatus::UNPROCESSABLE_ENTITY,
                                    Json(json!({"message": "Validation Failed"})),
                                )
                            }
                        }
                    },
                ),
            )
            .route(
                "/repos/{owner}/{repo}/labels",
                post(move |Json(body): Json<Value>| {
                    let (calls, exists) = (create_calls.clone(), exists.clone());
                    async move {
                        calls.locked().push(format!("CREATE {}", body["name"]));
                        *exists.locked() = true;
                        (AxStatus::CREATED, Json(body))
                    }
                }),
            )
            .route(
                "/repos/{owner}/{repo}/issues/{n}/labels/{label}",
                delete(move |Path((_o, _r, n, label)): Path<(String, String, u64, String)>| {
                    let calls = del_calls.clone();
                    async move {
                        calls.locked().push(format!("DELETE #{n} {label}"));
                        (AxStatus::NOT_FOUND, Json(json!({"message": "Label does not exist"})))
                    }
                }),
            )
    }

    #[tokio::test]
    async fn prioritizing_creates_the_missing_label_then_adds_it() {
        let calls = Calls::default();
        let base = serve(labels_router(calls.clone(), false)).await;
        GithubClient::new(&base, "t")
            .set_priority_label("acme", "web", 5, true)
            .await
            .unwrap();
        assert_eq!(
            *calls.locked(),
            vec![
                "POST acme/web#5 [\"fleet-priority\"]",
                "CREATE \"fleet-priority\"",
                "POST acme/web#5 [\"fleet-priority\"]",
            ]
        );
    }

    #[tokio::test]
    async fn removing_a_label_the_pull_request_lacks_succeeds() {
        let calls = Calls::default();
        let base = serve(labels_router(calls.clone(), true)).await;
        GithubClient::new(&base, "t")
            .set_priority_label("acme", "web", 5, false)
            .await
            .unwrap();
        assert_eq!(*calls.locked(), vec!["DELETE #5 fleet-priority"]);
    }

    #[tokio::test]
    async fn a_refused_label_change_names_the_token_permission() {
        let router = Router::new().route(
            "/repos/{owner}/{repo}/issues/{n}/labels",
            axum::routing::post(|| async {
                (
                    AxStatus::FORBIDDEN,
                    Json(json!({"message": "Resource not accessible by personal access token"})),
                )
            }),
        );
        let base = serve(router).await;
        let err = GithubClient::new(&base, "t")
            .set_priority_label("acme", "web", 5, true)
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("acme/web's pull requests"), "{text}");
        assert!(text.contains("\"Pull requests: write\""), "{text}");
        assert!(text.contains("`repo`"), "{text}");
    }

    #[tokio::test]
    async fn unknown_account_kind_keeps_organization_mode() {
        let base = serve(Router::new()).await;
        assert_eq!(
            GithubClient::new(&base, "t").account_kind("acme").await,
            AccountKind::Organization
        );
    }

    #[tokio::test]
    async fn filtered_jobs_with_higher_total_count_and_no_next_link_is_not_truncated() {
        let router = Router::new()
            .route(
                "/repos/{org}/{repo}/actions/runs",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let runs = if q["status"] == "in_progress" {
                        json!([{"id": 42}])
                    } else {
                        json!([])
                    };
                    Json(json!({"total_count": 1, "workflow_runs": runs}))
                }),
            )
            .route(
                "/repos/{org}/{repo}/actions/runs/{run}/jobs",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let page: u64 = q["page"].parse().unwrap();
                    let jobs = if page == 1 {
                        json!([{"id": 100, "run_id": 42, "name": "build", "status": "in_progress", "labels": ["self-hosted"]}])
                    } else {
                        json!([])
                    };
                    // Re-runs can report total_count across attempts while filter=latest returns only latest.
                    Json(json!({"total_count": 4, "jobs": jobs}))
                }),
            );
        let base = serve(router).await;
        let scope = RepoScope::Selected {
            repos: vec!["web".into()],
        };
        let scan = GithubClient::new(&base, "t").scan_jobs("acme", &scope).await.unwrap();
        assert!(
            !scan.truncated,
            "no next link and empty page 2 should not falsely truncate"
        );
        assert!(scan.issues.is_empty());
        assert_eq!(scan.jobs.len(), 1);
    }

    #[tokio::test]
    async fn zero_workflow_repos_are_skipped_and_cached() {
        let run_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wf_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runs = run_hits.clone();
        let wfs = wf_hits.clone();
        let router = Router::new()
            .route(
                "/orgs/{org}/repos",
                get(|| async { Json(json!([{"name": "app"}, {"name": "notes-meta"}])) }),
            )
            .route(
                "/repos/{org}/{repo}/actions/workflows",
                get(move |Path((_org, repo)): Path<(String, String)>| {
                    let wfs = wfs.clone();
                    async move {
                        if repo == "notes-meta" {
                            wfs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        let total = if repo == "notes-meta" { 0 } else { 3 };
                        Json(json!({"total_count": total, "workflows": []}))
                    }
                }),
            )
            .route(
                "/repos/{org}/{repo}/actions/runs",
                get(move |Path((_org, repo)): Path<(String, String)>| {
                    let runs = runs.clone();
                    async move {
                        if repo == "notes-meta" {
                            runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        Json(json!({"total_count": 0, "workflow_runs": []}))
                    }
                }),
            );
        let base = serve(router).await;
        let client = GithubClient::new(&base, "t");
        for _ in 0..4 {
            let scan = client
                .scan_jobs("acme", &RepoScope::Recent { max_repos: 10 })
                .await
                .unwrap();
            assert_eq!(scan.repos_scanned, vec!["app"]);
            assert_eq!(scan.repos_without_workflows, vec!["notes-meta"]);
            assert!(!scan.truncated);
        }
        // Only the very first scan probes workflows (1 hit) and at most 2 concurrent run reads
        // before the cache populates; the next 3 scans make zero requests for notes-meta.
        assert_eq!(wf_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            run_hits.load(std::sync::atomic::Ordering::SeqCst) <= 2,
            "cached zero-workflow repo should never be polled on later scans"
        );
    }

    #[tokio::test]
    async fn inaccessible_repos_report_exact_repo_and_reason() {
        let router = Router::new()
            .route(
                "/orgs/{org}/repos",
                get(|| async { Json(json!([{"name": "good"}, {"name": "locked"}, {"name": "gone"}])) }),
            )
            .route(
                "/repos/{org}/{repo}/actions/runs",
                get(|Path((_org, repo)): Path<(String, String)>| async move {
                    match repo.as_str() {
                        "locked" => (
                            AxStatus::FORBIDDEN,
                            Json(json!({"message": "Resource not accessible by personal access token"})),
                        ),
                        "gone" => (AxStatus::NOT_FOUND, Json(json!({"message": "Not Found"}))),
                        _ => (AxStatus::OK, Json(json!({"total_count": 0, "workflow_runs": []}))),
                    }
                }),
            );
        let base = serve(router).await;
        let scan = GithubClient::new(&base, "t")
            .scan_jobs("acme", &RepoScope::Recent { max_repos: 10 })
            .await
            .unwrap();
        assert!(scan.truncated);
        assert_eq!(scan.issues.len(), 2);
        assert_eq!(scan.issues[0].repo, "acme/gone");
        assert!(scan.issues[0].reason.contains("404"), "{}", scan.issues[0].reason);
        assert_eq!(scan.issues[1].repo, "acme/locked");
        assert!(scan.issues[1].reason.contains("403"), "{}", scan.issues[1].reason);
    }
}
