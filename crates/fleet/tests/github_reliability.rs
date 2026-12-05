//! GitHub pagination, independent poll failures, and secret-store failures use only local fakes.
#![expect(clippy::unwrap_used, reason = "test fixtures fail the test loudly")]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use fleet::engine::{Engine, MemorySecrets, SecretStore};
use fleet::github::{GithubClient, GithubError};
use fleet::model::{AccountKind, AppConfig, JobPullRequest, OrgAuth, OrgConfig, RepoScope};
use serde_json::{Value, json};

mod common;
use common::serve;

fn scope() -> RepoScope {
    RepoScope::Selected {
        repos: vec!["web".into()],
    }
}

fn job(id: u64, run: u64, status: &str) -> Value {
    json!({"id": id, "run_id": run, "name": "build", "status": status, "labels": ["self-hosted"]})
}

#[tokio::test]
async fn total_counts_paginate_runs_and_jobs_before_filtering_completed_jobs() {
    let app = Router::new()
        .route("/repos/{org}/{repo}/actions/runs", get(|Query(q): Query<HashMap<String, String>>| async move {
            let page: u64 = q["page"].parse().unwrap();
            if q["status"] == "queued" {
                Json(json!({"total_count": 0, "workflow_runs": []}))
            } else {
                assert!(page <= 2);
                Json(json!({"total_count": 2, "workflow_runs": [{"id": page}]}))
            }
        }))
        .route("/repos/{org}/{repo}/actions/runs/{run}/jobs", get(
            |Path((_o, _r, run)): Path<(String, String, u64)>, Query(q): Query<HashMap<String, String>>| async move {
                let page: u64 = q["page"].parse().unwrap();
                assert!(page <= 2);
                Json(json!({"total_count": 2, "jobs": [job(run * 10 + page, run, if page == 1 {"completed"} else {"queued"})]}))
            },
        ));
    let base = serve(app).await;
    let scan = GithubClient::new(&base, "fake")
        .scan_jobs("acme", &scope())
        .await
        .unwrap();
    assert_eq!(scan.jobs.iter().map(|job| job.id).collect::<Vec<_>>(), vec![12, 22]);
    assert_eq!(scan.repos_scanned, vec!["web"]);
    assert!(!scan.truncated);
}

#[tokio::test]
async fn link_pagination_survives_conditional_cached_responses() {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let app = Router::new()
        .route(
            "/repos/{org}/{repo}/actions/runs",
            get(move |headers: HeaderMap, Query(q): Query<HashMap<String, String>>| {
                let hits = seen.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if headers.contains_key("if-none-match") {
                        return StatusCode::NOT_MODIFIED.into_response();
                    }
                    let page: u64 = q["page"].parse().unwrap();
                    let mut headers = HeaderMap::new();
                    headers.insert("etag", "\"cached\"".parse().unwrap());
                    let runs = if q["status"] == "in_progress" {
                        if page == 1 {
                            // Only the continuation signal is used; authorization never follows this URL.
                            headers.insert(
                                "link",
                                "<https://untrusted.invalid/page2>; rel=\"next\"".parse().unwrap(),
                            );
                        }
                        assert!(page <= 2);
                        json!([{"id": page}])
                    } else {
                        json!([])
                    };
                    (headers, Json(json!({"workflow_runs": runs}))).into_response()
                }
            }),
        )
        .route(
            "/repos/{org}/{repo}/actions/runs/{run}/jobs",
            get(|Path((_o, _r, run)): Path<(String, String, u64)>| async move {
                Json(json!({"total_count": 1, "jobs": [job(run, run, "queued")]}))
            }),
        );
    let base = serve(app).await;
    let client = GithubClient::new(&base, "fake");
    let first = client.scan_jobs("acme", &scope()).await.unwrap();
    let second = client.scan_jobs("acme", &scope()).await.unwrap();
    assert_eq!(first.jobs.iter().map(|job| job.id).collect::<Vec<_>>(), vec![1, 2]);
    assert!(!first.truncated);
    assert_eq!(
        first,
        fleet::model::JobScan {
            started_at: first.started_at,
            ..second
        }
    );
    assert_eq!(hits.load(Ordering::SeqCst), 6);
}

#[tokio::test]
async fn repository_scopes_are_read_whole_without_a_cap() {
    let app = Router::new()
        .route(
            "/orgs/{org}/repos",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q["per_page"], "2");
                assert_eq!(q["page"], "1");
                Json(json!([{"name": "web"}, {"name": "api"}]))
            }),
        )
        .route(
            "/repos/{org}/{repo}/actions/runs",
            get(|| async { Json(json!({"total_count": 0, "workflow_runs": []})) }),
        );
    let base = serve(app).await;
    let client = GithubClient::new(&base, "fake");
    let recent = client
        .scan_jobs("acme", &RepoScope::Recent { max_repos: 2 })
        .await
        .unwrap();
    assert_eq!(recent.repos_scanned, vec!["web", "api"]);
    assert!(!recent.truncated, "configured recent scope is not an incomplete scan");
    let repos = (0..120).map(|id| format!("repo{id}")).collect();
    let all = client.scan_jobs("acme", &RepoScope::Selected { repos }).await.unwrap();
    assert!(!all.truncated);
    assert_eq!(all.repos_scanned.len(), 120);
    // A disabled or zero repository scope should not make any HTTP requests.
    let offline = GithubClient::new("http://127.0.0.1:1", "fake");
    assert_eq!(
        offline.scan_jobs("acme", &RepoScope::None).await.unwrap(),
        Default::default()
    );
    let empty = offline
        .scan_jobs("acme", &RepoScope::Recent { max_repos: 0 })
        .await
        .unwrap();
    assert_eq!(
        empty,
        fleet::model::JobScan {
            started_at: empty.started_at,
            ..Default::default()
        }
    );
}

async fn capped_scan(cap_runs: bool, cap_jobs: bool) -> (fleet::model::JobScan, usize, usize) {
    let run_hits = Arc::new(AtomicUsize::new(0));
    let job_hits = Arc::new(AtomicUsize::new(0));
    let runs = run_hits.clone();
    let jobs = job_hits.clone();
    let app = Router::new()
        .route(
            "/repos/{org}/{repo}/actions/runs",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let hits = runs.clone();
                async move {
                    if q["status"] == "queued" {
                        return Json(json!({"total_count": 0, "workflow_runs": []}));
                    }
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"total_count": if cap_runs {10000} else {1}, "workflow_runs": [{"id": 1}]}))
                }
            }),
        )
        .route(
            "/repos/{org}/{repo}/actions/runs/{run}/jobs",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let hits = jobs.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let page: u64 = q["page"].parse().unwrap();
                    Json(json!({"total_count": if cap_jobs {10000} else {1}, "jobs": [job(page, 1, "queued")]}))
                }
            }),
        );
    let base = serve(app).await;
    let scan = GithubClient::new(&base, "fake")
        .scan_jobs("acme", &scope())
        .await
        .unwrap();
    (scan, run_hits.load(Ordering::SeqCst), job_hits.load(Ordering::SeqCst))
}

#[tokio::test]
async fn run_and_job_bounds_each_mark_scan_incomplete() {
    let (runs, run_hits, job_hits) = capped_scan(true, false).await;
    assert!(runs.truncated);
    assert_eq!(runs.jobs.len(), 1);
    assert_eq!((run_hits, job_hits), (4, 1));
    let (jobs, run_hits, job_hits) = capped_scan(false, true).await;
    assert!(jobs.truncated);
    assert_eq!(jobs.jobs.len(), 10);
    assert_eq!((run_hits, job_hits), (1, 10));
}

#[tokio::test]
async fn runner_bound_reports_error_instead_of_partial_success() {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let app = Router::new().route("/orgs/{org}/actions/runners", get(move || {
        let hits = seen.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            Json(json!({"total_count": 10000, "runners": [{"id": 1, "name": "fake", "status": "online", "busy": false}]}))
        }
    }));
    let base = serve(app).await;
    let error = GithubClient::new(&base, "fake").org_runners("acme").await.unwrap_err();
    assert!(matches!(error, GithubError::Incomplete(_)));
    assert_eq!(hits.load(Ordering::SeqCst), 20);
}

fn configured_engine(dir: &std::path::Path, base: String, secrets: Arc<dyn SecretStore>) -> Engine {
    let config = AppConfig {
        orgs: vec![OrgConfig {
            login: "acme".into(),
            api_base: base,
            repo_scope: scope(),
            added_at: Utc::now(),
            auth: OrgAuth::Token,
            kind: Default::default(),
        }],
        ..Default::default()
    };
    let path = dir.join("config.json");
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    Engine::load(path, secrets).unwrap()
}

#[tokio::test]
async fn runner_and_job_errors_recover_independently_and_keep_last_good_data() {
    let runner_failed = Arc::new(AtomicBool::new(false));
    let job_failed = Arc::new(AtomicBool::new(false));
    let runners = runner_failed.clone();
    let jobs = job_failed.clone();
    let app = Router::new()
        .route("/orgs/{org}/actions/runners", get(move || {
            let failed = runners.clone();
            async move {
                if failed.load(Ordering::SeqCst) {
                    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"message": "runner failure"})))
                } else {
                    (StatusCode::OK, Json(json!({"total_count": 1, "runners": [{"id": 7, "name": "fake", "status": "online", "busy": false}]})))
                }
            }
        }))
        .route("/repos/{org}/{repo}/actions/runs", get(move |Query(q): Query<HashMap<String, String>>| {
            let failed = jobs.clone();
            async move {
                if failed.load(Ordering::SeqCst) {
                    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"message": "job failure"})))
                } else {
                    let ids = if q["status"] == "queued" { json!([{"id": 1}]) } else { json!([]) };
                    (StatusCode::OK, Json(json!({"total_count": ids.as_array().unwrap().len(), "workflow_runs": ids})))
                }
            }
        }))
        .route("/repos/{org}/{repo}/actions/runs/{run}/jobs", get(|| async {
            Json(json!({"total_count": 1, "jobs": [job(1, 1, "queued")]}))
        }));
    let base = serve(app).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    secrets.set("acme", "fake").unwrap();
    let engine = configured_engine(dir.path(), base, secrets);
    engine.poll_github_runners().await;
    engine.poll_github_jobs().await;
    let good = engine.view();
    assert!(good.queue.complete);
    let runner_at = good.orgs[0].runners_as_of;
    let job_at = good.orgs[0].jobs_as_of;

    runner_failed.store(true, Ordering::SeqCst);
    job_failed.store(true, Ordering::SeqCst);
    engine.poll_github_jobs().await;
    engine.poll_github_runners().await;
    let failed = engine.view();
    let error = failed.orgs[0].error.as_ref().unwrap();
    assert!(
        error.contains("runner failure") && error.contains("job failure"),
        "{error}"
    );
    assert_eq!(failed.orgs[0].runners_as_of, runner_at);
    assert_eq!(failed.orgs[0].jobs_as_of, job_at);
    assert_eq!(failed.queue.jobs.len(), 1);
    assert!(!failed.queue.complete);

    runner_failed.store(false, Ordering::SeqCst);
    engine.poll_github_runners().await;
    assert!(engine.view().orgs[0].error.as_ref().unwrap().contains("job failure"));
    job_failed.store(false, Ordering::SeqCst);
    engine.poll_github_jobs().await;
    assert!(engine.view().orgs[0].error.is_none());
    assert!(engine.view().queue.complete);

    runner_failed.store(true, Ordering::SeqCst);
    engine.poll_github_runners().await;
    engine.poll_github_jobs().await;
    assert!(engine.view().orgs[0].error.as_ref().unwrap().contains("runner failure"));
    runner_failed.store(false, Ordering::SeqCst);
    engine.poll_github_runners().await;
    assert!(engine.view().orgs[0].error.is_none());
}

struct BrokenSecrets {
    thread: Mutex<Option<std::thread::ThreadId>>,
}

impl SecretStore for BrokenSecrets {
    fn get(&self, _account: &str) -> Result<Option<String>, String> {
        *self.thread.lock().unwrap() = Some(std::thread::current().id());
        Err("Keychain is locked".into())
    }
    fn set(&self, _account: &str, _value: &str) -> Result<(), String> {
        unreachable!()
    }
    fn delete(&self, _account: &str) -> Result<(), String> {
        unreachable!()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn secret_read_failures_preserve_cause_and_run_off_async_thread() {
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(BrokenSecrets {
        thread: Mutex::new(None),
    });
    let engine = configured_engine(dir.path(), "http://127.0.0.1:1".into(), secrets.clone());
    engine.poll_github_runners().await;
    let runner = engine.view();
    assert!(runner.orgs[0].has_token);
    assert!(runner.orgs[0].error.as_ref().unwrap().contains("Keychain is locked"));
    assert_ne!(secrets.thread.lock().unwrap().unwrap(), std::thread::current().id());
    engine.poll_github_jobs().await;
    let jobs = engine.view();
    assert!(jobs.orgs[0].has_token);
    assert!(jobs.orgs[0].error.as_ref().unwrap().contains("Jobs:"));
    assert_ne!(secrets.thread.lock().unwrap().unwrap(), std::thread::current().id());
}

#[tokio::test]
async fn absent_secret_is_reported_from_either_poll() {
    for jobs_first in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let engine = configured_engine(
            dir.path(),
            "http://127.0.0.1:1".into(),
            Arc::new(MemorySecrets::default()),
        );
        if jobs_first {
            engine.poll_github_jobs().await;
        } else {
            engine.poll_github_runners().await;
        }
        let view = engine.view();
        assert!(!view.orgs[0].has_token);
        assert_eq!(
            view.orgs[0].error.as_deref(),
            Some("No token in the Keychain for this organization.")
        );
    }
}

#[tokio::test]
async fn inventory_repositories_replace_the_organization_repository_scan() {
    let listed = Arc::new(AtomicUsize::new(0));
    let scanned = Arc::new(Mutex::new(Vec::new()));
    let (list_hits, runs) = (listed.clone(), scanned.clone());
    let app = Router::new()
        .route(
            "/orgs/{org}/repos",
            get(move || {
                list_hits.fetch_add(1, Ordering::SeqCst);
                async { Json(json!([{"name": "other"}])) }
            }),
        )
        .route(
            "/repos/{org}/{repo}/actions/runs",
            get(move |Path((org, repo)): Path<(String, String)>| {
                runs.lock().unwrap().push(format!("{org}/{repo}"));
                async { Json(json!({"total_count": 0, "workflow_runs": []})) }
            }),
        );
    let base = serve(app).await;
    let dir = tempfile::tempdir().unwrap();
    let inventory = dir.path().join("fleet.toml");
    let example = include_str!("../../../inventory/fleet.example.toml");
    std::fs::write(
        &inventory,
        format!("repositories = [\"acme/web\", \"acme/api\", \"elsewhere/tool\"]\n{example}"),
    )
    .unwrap();
    let config = AppConfig {
        orgs: vec![OrgConfig {
            login: "acme".into(),
            api_base: base,
            repo_scope: RepoScope::Recent { max_repos: 10 },
            added_at: Utc::now(),
            auth: OrgAuth::Token,
            kind: Default::default(),
        }],
        inventory_path: Some(inventory.display().to_string()),
        ..Default::default()
    };
    let path = dir.path().join("config.json");
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    secrets.set("acme", "fake").unwrap();
    let engine = Engine::load(path, secrets).unwrap();
    engine.poll_github_jobs().await;
    assert_eq!(
        listed.load(Ordering::SeqCst),
        0,
        "listed repositories are never scanned for"
    );
    let mut scanned = scanned.lock().unwrap().clone();
    scanned.sort();
    scanned.dedup();
    assert_eq!(scanned, vec!["acme/api", "acme/web"]);
}

#[tokio::test]
async fn inventory_repositories_replace_the_organization_runner_list() {
    let org_hits = Arc::new(AtomicUsize::new(0));
    let read = Arc::new(Mutex::new(Vec::new()));
    let (org_runner_hits, repo_reads) = (org_hits.clone(), read.clone());
    let app = Router::new()
        .route(
            "/orgs/{org}/actions/runners",
            get(move || {
                org_runner_hits.fetch_add(1, Ordering::SeqCst);
                async { Json(json!({"total_count": 0, "runners": []})) }
            }),
        )
        .route(
            "/repos/{org}/{repo}/actions/runners",
            get(move |Path((org, repo)): Path<(String, String)>| {
                repo_reads.lock().unwrap().push(format!("{org}/{repo}"));
                async { Json(json!({"total_count": 0, "runners": []})) }
            }),
        );
    let base = serve(app).await;
    let dir = tempfile::tempdir().unwrap();
    let inventory = dir.path().join("fleet.toml");
    let example = include_str!("../../../inventory/fleet.example.toml");
    std::fs::write(
        &inventory,
        format!("repositories = [\"acme/web\", \"acme/api\", \"elsewhere/tool\"]\n{example}"),
    )
    .unwrap();
    let config = AppConfig {
        orgs: vec![OrgConfig {
            login: "acme".into(),
            api_base: base,
            repo_scope: RepoScope::Recent { max_repos: 10 },
            added_at: Utc::now(),
            auth: OrgAuth::Token,
            kind: AccountKind::Organization,
        }],
        inventory_path: Some(inventory.display().to_string()),
        ..Default::default()
    };
    let path = dir.path().join("config.json");
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    secrets.set("acme", "fake").unwrap();
    let engine = Engine::load(path, secrets).unwrap();
    engine.poll_github_runners().await;
    assert_eq!(
        org_hits.load(Ordering::SeqCst),
        0,
        "an explicit repository list skips the organization runner list"
    );
    let mut read = read.lock().unwrap().clone();
    read.sort();
    assert_eq!(read, vec!["acme/api", "acme/web"]);
}

#[tokio::test]
async fn inventory_listed_jobs_reach_the_queue_when_the_saved_scope_is_none() {
    let app = Router::new()
        .route(
            "/repos/{org}/{repo}/actions/runs",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let ids = if q["status"] == "queued" {
                    json!([{"id": 1}])
                } else {
                    json!([])
                };
                Json(json!({"total_count": ids.as_array().unwrap().len(), "workflow_runs": ids}))
            }),
        )
        .route(
            "/repos/{org}/{repo}/actions/runs/{run}/jobs",
            get(|| async { Json(json!({"total_count": 1, "jobs": [job(1, 1, "queued")]})) }),
        );
    let base = serve(app).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    secrets.set("acme", "fake").unwrap();
    let config = AppConfig {
        orgs: vec![OrgConfig {
            login: "acme".into(),
            api_base: base,
            repo_scope: RepoScope::None,
            added_at: Utc::now(),
            auth: OrgAuth::Token,
            kind: Default::default(),
        }],
        ..Default::default()
    };
    let path = dir.path().join("config.json");
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let engine = Engine::load(path, secrets).unwrap();
    let inventory = dir.path().join("fleet.toml");
    let example = include_str!("../../../inventory/fleet.example.toml");
    std::fs::write(&inventory, format!("repositories = [\"acme/web\"]\n{example}")).unwrap();
    engine
        .set_inventory_path(Some(inventory.display().to_string()))
        .unwrap();

    engine.poll_github_jobs().await;
    let view = engine.view();
    assert_eq!(view.orgs[0].repos_scanned, 1);
    assert_eq!(
        view.queue.jobs.len(),
        1,
        "the inventory-listed job must reach the queue"
    );
    assert!(view.queue.complete);
    assert_eq!(
        engine.config().orgs[0].repo_scope,
        RepoScope::None,
        "the saved scope is kept"
    );
}

#[tokio::test]
async fn prioritizing_labels_the_pull_request_and_the_view_shows_it_after_the_rescan() {
    let labeled = Arc::new(AtomicBool::new(false));
    let closed = Arc::new(AtomicBool::new(false));
    let state = closed.clone();
    let writes = Arc::new(Mutex::new(Vec::<String>::new()));
    let (read, write, log) = (labeled.clone(), labeled.clone(), writes.clone());
    let app = Router::new()
        .route(
            "/repos/{org}/{repo}/actions/runs",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let runs = if q["status"] == "queued" {
                    json!([{"id": 1, "pull_requests": [{"number": 5}]}])
                } else {
                    json!([])
                };
                let total = runs.as_array().map_or(0, Vec::len);
                Json(json!({"total_count": total, "workflow_runs": runs}))
            }),
        )
        .route(
            "/repos/{org}/{repo}/actions/runs/{run}/jobs",
            get(|| async { Json(json!({"total_count": 1, "jobs": [job(10, 1, "queued")]})) }),
        )
        .route(
            "/repos/{org}/{repo}/pulls",
            get(move || {
                let labels = if read.load(Ordering::SeqCst) {
                    json!([{"name": "fleet-priority"}])
                } else {
                    json!([])
                };
                async move {
                    Json(json!([{"number": 5, "head": {"ref": "feature", "repo": {"full_name": "acme/web"}}, "labels": labels}]))
                }
            }),
        )
        .route(
            "/repos/{org}/{repo}/pulls/{n}",
            get(move || {
                let state = if state.load(Ordering::SeqCst) { "closed" } else { "open" };
                async move { Json(json!({"number": 5, "state": state, "head": {"ref": "feature", "repo": {"full_name": "acme/web"}}})) }
            }),
        )
        .route(
            "/repos/{org}/{repo}/issues/{n}/labels",
            axum::routing::post(move |Path((o, r, n)): Path<(String, String, u64)>| {
                write.store(true, Ordering::SeqCst);
                log.lock().unwrap().push(format!("{o}/{r}#{n}"));
                async { Json(json!([{"name": "fleet-priority"}])) }
            }),
        );
    let base = serve(app).await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemorySecrets::default());
    secrets.set("acme", "fake").unwrap();
    let engine = configured_engine(dir.path(), base, secrets);
    let link = |engine: &Engine| engine.view().queue.jobs[0].job.pull_request.clone();

    let unscanned = engine
        .set_pull_request_priority("acme", "acme/web", 5, true)
        .await
        .unwrap_err();
    assert_eq!(
        unscanned.to_string(),
        "The latest job scan doesn't show a job from open pull request #5 in acme/web. Wait for the next scan, then try again."
    );
    engine.poll_github_jobs().await;
    let not_a_job = engine
        .set_pull_request_priority("acme", "acme/web", 7, true)
        .await
        .unwrap_err();
    assert!(not_a_job.to_string().contains("pull request #7"), "{not_a_job}");
    assert_eq!(
        link(&engine),
        JobPullRequest::Open {
            number: 5,
            prioritized: false
        }
    );

    let err = engine
        .set_pull_request_priority("acme", "someone/web", 5, true)
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "someone/web isn't a repository of acme.");
    assert!(
        writes.lock().unwrap().is_empty(),
        "a repository outside the account is never written"
    );

    closed.store(true, Ordering::SeqCst);
    let closed_now = engine
        .set_pull_request_priority("acme", "acme/web", 5, true)
        .await
        .unwrap_err();
    assert_eq!(
        closed_now.to_string(),
        "Pull request #5 in acme/web isn't open now. Fleet didn't add the label."
    );
    assert!(
        writes.lock().unwrap().is_empty(),
        "a pull request closed since the scan is never labeled"
    );
    closed.store(false, Ordering::SeqCst);
    engine
        .set_pull_request_priority("acme", "acme/web", 5, true)
        .await
        .unwrap();
    assert_eq!(*writes.lock().unwrap(), vec!["acme/web#5"]);
    assert_eq!(
        link(&engine),
        JobPullRequest::Open {
            number: 5,
            prioritized: true
        }
    );
}

#[tokio::test]
async fn exactly_three_full_pages_of_pull_requests_is_a_complete_read() {
    let app = Router::new()
        .route(
            "/repos/{org}/{repo}/actions/runs",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let runs = if q["status"] == "queued" { json!([{"id": 1}]) } else { json!([]) };
                let total = runs.as_array().map_or(0, Vec::len);
                Json(json!({"total_count": total, "workflow_runs": runs}))
            }),
        )
        .route(
            "/repos/{org}/{repo}/actions/runs/{run}/jobs",
            get(|| async { Json(json!({"total_count": 1, "jobs": [job(10, 1, "queued")]})) }),
        )
        .route(
            "/repos/{org}/{repo}/pulls",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let page: u64 = q["page"].parse().unwrap();
                assert!(page <= 3);
                let pulls: Vec<Value> = (0..100)
                    .map(|i| json!({"number": page * 100 + i, "head": {"ref": format!("b{page}-{i}"), "repo": {"full_name": "acme/web"}}}))
                    .collect();
                let mut headers = HeaderMap::new();
                if page < 3 {
                    headers.insert("link", "<https://api.invalid/next>; rel=\"next\"".parse().unwrap());
                }
                (headers, Json(pulls))
            }),
        );
    let base = serve(app).await;
    let scan = GithubClient::new(&base, "fake")
        .scan_jobs("acme", &scope())
        .await
        .unwrap();
    assert_eq!(scan.jobs[0].pull_request, JobPullRequest::None);
}
