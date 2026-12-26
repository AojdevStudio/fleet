//! Pure derivation: (config, observations, plan inputs, now, source) -> FleetView.
//!
//! Rules the UI relies on:
//! - Ordering is by name only, never by status, so rows don't jump.
//! - Old data is kept and flagged `stale`; it is never replaced by zeros.
//! - "Installed" comes from SSH; "connected" and "doing work" come from GitHub.
//! - A current job is shown only when GitHub's jobs API links it to the runner.
//! - Elapsed time alone never marks a running job as stuck. A queued job is
//!   stuck when no runner matches it, when every match is offline or has no
//!   fresh status, or when it had waited past [`STUCK_AFTER`] when the last
//!   job scan began while a matching runner is idle. A runner-up pool's job is stuck when the
//!   coordinator doesn't list it (see [`crate::unlisted`]).

use std::collections::{HashMap, HashSet};

use crate::desired::model::LocalRunner;
use chrono::{DateTime, Duration, Utc};

use crate::fleet_plan::{FleetPlanInputs, FleetPlanStatus};
use crate::labels;
use crate::model::*;

#[path = "derive_machines.rs"]
mod machines;

pub const SSH_STALE_AFTER: Duration = Duration::seconds(150);
pub const GITHUB_STALE_AFTER: Duration = Duration::seconds(150);
pub const JOBS_STALE_AFTER: Duration = Duration::seconds(300);
/// A queued job that waits this long while a matching runner is idle is stuck.
pub const STUCK_AFTER_SECS: u32 = 30 * 60;
pub const STUCK_AFTER: Duration = Duration::seconds(STUCK_AFTER_SECS as i64);

pub fn derive(
    config: &AppConfig,
    obs: &Observations,
    plan: &FleetPlanInputs,
    now: DateTime<Utc>,
    source: DataSource,
) -> FleetView {
    let mut view = derive_without_issues(config, obs, plan, now, source);
    view.broker = (&obs.broker).into();
    let cleared = match source {
        DataSource::Demo => crate::demo::cleared_issues(),
        DataSource::Live => Default::default(),
    };
    crate::issues::attach(&mut view, |i| cleared.get(&i.id) == Some(&i.fingerprint));
    view
}

/// [`derive`] without attention findings and without the Fleet broker's board, for callers that
/// attach live monitoring first.
pub(crate) fn derive_without_issues(
    config: &AppConfig,
    obs: &Observations,
    plan: &FleetPlanInputs,
    now: DateTime<Utc>,
    source: DataSource,
) -> FleetView {
    let plan = observed_plan(plan, obs, now);
    let plan = &plan;
    let checked = machines::Checked::build(plan);
    let gh = GithubIndex::build(config, obs, now);
    let mut matched: HashSet<String> = HashSet::new();
    let machines::Machines { fleet, devices } =
        machines::assemble(config, obs, plan, checked.as_ref(), &gh, &mut matched, now);

    let mut pools = crate::runner_up::view(obs);
    if let Some(pools) = &mut pools {
        link_places(pools, obs, plan, &fleet);
    }
    let places = pools.as_ref().map_or(&[][..], |p| p.places.as_slice());
    let (mut pool_runners, mut unmatched_runners): (Vec<RunnerView>, Vec<RunnerView>) = gh
        .runners
        .iter()
        .filter(|r| !matched.contains(&r.key))
        .map(|r| {
            let mut view = runner_view(r.key.clone(), None, Some(r), None, &gh);
            view.place = crate::runner_up::place_for_runner(&r.runner.name, places).map(|p| p.id.clone());
            view
        })
        .partition(|r| r.place.is_some());
    unmatched_runners.sort_by_key(|r| (r.org.clone(), r.name.to_lowercase(), r.key.clone()));
    pool_runners.sort_by_key(|r| (r.place.clone(), r.name.to_lowercase(), r.key.clone()));

    let all_runners: Vec<&RunnerView> = fleet
        .iter()
        .flat_map(|m| m.runners.iter())
        .chain(&pool_runners)
        .chain(&unmatched_runners)
        .collect();
    let queue = queue_view(config, obs, &gh, &all_runners, now);
    let summary = summarize(&fleet, &all_runners, &queue);
    let rollout = crate::rollout::view(plan.inventory.as_ref().and_then(|i| i.as_ref().ok()), &all_runners);

    let mut view = FleetView {
        generated_at: now,
        source,
        summary,
        issues: Vec::new(),
        machines: fleet,
        unmatched_runners,
        pool_runners,
        tailnet_devices: devices,
        queue,
        orgs: org_statuses(config, obs),
        tailnet: TailnetStatusView {
            local_online: obs.tailscale.last_good().and_then(|t| t.value.local_online),
            available: obs.tailscale.last_good().is_some(),
            tailnet_name: obs.tailscale.last_good().and_then(|t| t.value.tailnet_name.clone()),
            as_of: obs.tailscale.last_good().map(|t| t.at),
            error: obs.tailscale.error().map(|e| e.value.clone()),
            magic_dns: obs.tailscale.last_good().is_some_and(|t| t.value.magic_dns),
        },
        plan: plan_status(plan, checked.as_ref()),
        monitoring: crate::monitoring::FleetMonitoring::default(),
        pools,
        rollout,
        broker: crate::broker::view::BrokerView::default(),
        settings_revision: 0,
    };
    if source == DataSource::Demo {
        crate::monitoring::demo::attach(&mut view, now);
    }
    view
}

/// Links each pool place to its machine from runner-up's config and the machines' inventory hosts.
fn link_places(
    pools: &mut crate::runner_up::PoolsView,
    obs: &Observations,
    plan: &FleetPlanInputs,
    fleet: &[MachineView],
) {
    // Which machine a place runs on is current state, so a failed read links nothing.
    let Some(report) = obs.pools.as_ref().and_then(|p| p.report().current()) else {
        return;
    };
    let hosts: Vec<crate::runner_up::PlaceHost<'_>> = fleet
        .iter()
        .filter_map(|m| {
            let host = &m.desired.as_ref()?.host;
            let written = host.ssh_target.as_deref();
            let resolved = written.and_then(|t| plan.ssh_hosts.get(t)).map(String::as_str);
            Some(crate::runner_up::PlaceHost {
                host_id: &host.id,
                destinations: written.into_iter().chain(resolved).map(str::to_string).collect(),
                machine_id: &m.id,
            })
        })
        .collect();
    crate::runner_up::link_places(pools, &report.value.config.machine_ssh, &hosts);
}

/// The latest SSH reads also inform drift, without changing stored reviews.
fn observed_plan(plan: &FleetPlanInputs, obs: &Observations, now: DateTime<Utc>) -> FleetPlanInputs {
    let mut plan = plan.clone();
    if let (Some(Ok(inventory)), Some(snapshot)) = (&plan.inventory, &mut plan.snapshot) {
        for host in &inventory.hosts {
            let Some(observation) = obs
                .machines
                .get(&inventory_machine_key(&host.id))
                .filter(|o| o.target == *host)
            else {
                continue;
            };
            if let Some(report) = observation.report.last_good()
                && plan.host_checked_at.get(&host.id).is_none_or(|at| report.at >= *at)
            {
                for name in host.runner_names() {
                    snapshot.local.remove(name);
                }
                snapshot.local.extend(report.value.runners.clone());
                snapshot.host_errors.remove(&host.id);
                plan.host_checked_at.insert(host.id.clone(), report.at);
            }
            if let Some(error) = observation.report.error()
                && plan.host_checked_at.get(&host.id).is_none_or(|at| error.at >= *at)
            {
                snapshot.host_errors.insert(host.id.clone(), error.value.clone());
            } else if observation.report.last_good().is_some_and(|r| {
                now - r.at > SSH_STALE_AFTER && plan.host_checked_at.get(&host.id).is_none_or(|at| r.at >= *at)
            }) {
                snapshot
                    .host_errors
                    .insert(host.id.clone(), "No recent SSH check.".into());
            }
        }
    }
    plan
}

/// Fleet-wide desired-state status for the UI.
fn plan_status(plan: &FleetPlanInputs, checked: Option<&machines::Checked>) -> FleetPlanStatus {
    let inventory = plan.inventory.as_ref();
    let snapshot = plan.snapshot.as_ref();
    let control = checked
        .map(|c| c.plan.iter().filter(|i| i.host == "control").cloned().collect())
        .unwrap_or_default();
    FleetPlanStatus {
        inventory_path: plan.inventory_path.clone(),
        inventory_error: inventory.and_then(|r| r.as_ref().err().cloned()),
        organization: inventory.and_then(|r| r.as_ref().ok()).map(|i| i.organization.clone()),
        github_error: snapshot.and_then(|s| s.github_error.clone()),
        policy_errors: snapshot.map(|s| s.policy_errors.clone()).unwrap_or_default(),
        control,
        checked_at: plan.checked_at,
        refreshing: plan.refreshing,
        control_checks: plan
            .doctor
            .as_ref()
            .map(|d| d.checks.iter().filter(|c| c.host == "control").cloned().collect())
            .unwrap_or_default(),
        checks_at: plan.doctor.as_ref().map(|d| d.checked_at),
        checks_error: plan.doctor.as_ref().and_then(|d| d.error.clone()),
        doctor_running: plan.doctor_running,
        operation: plan.operation.clone(),
    }
}

struct GhEntry {
    key: String,
    org: String,
    runner: GhRunner,
    at: DateTime<Utc>,
    stale: bool,
    idle_since: Option<DateTime<Utc>>,
}

struct GithubIndex {
    runners: Vec<GhEntry>,
    /// (org, lowercase name) -> index
    by_name: HashMap<(String, String), usize>,
    /// (org, runner id) -> in-progress jobs. Repository runners share IDs, so
    /// [`GithubIndex::current_job`] picks the job by repository and runner name.
    jobs_by_runner: HashMap<(String, u64), Vec<GhJob>>,
}

/// A GitHub runner's view key. An organization's runner list is one ID space,
/// but each repository numbers its own runners, so a repository runner's key
/// names its repository.
pub(crate) fn github_runner_key(org: &str, runner: &GhRunner) -> String {
    match &runner.repository {
        Some(repository) => format!("gh:{}:{}", repository.to_lowercase(), runner.id),
        None => format!("gh:{org}:{}", runner.id),
    }
}

impl GithubIndex {
    fn build(config: &AppConfig, obs: &Observations, now: DateTime<Utc>) -> Self {
        let mut idx = GithubIndex {
            runners: Vec::new(),
            by_name: HashMap::new(),
            jobs_by_runner: HashMap::new(),
        };
        for org_cfg in &config.orgs {
            let org = org_cfg.login.to_lowercase();
            let Some(o) = obs.github.get(&org) else { continue };
            if let Some(runners) = o.runners.last_good() {
                let stale = o.runners.current().is_none() || now - runners.at > GITHUB_STALE_AFTER;
                for r in &runners.value {
                    let i = idx.runners.len();
                    idx.by_name.insert((org.clone(), r.name.to_lowercase()), i);
                    idx.runners.push(GhEntry {
                        key: github_runner_key(&org, r),
                        org: org.clone(),
                        runner: r.clone(),
                        at: runners.at,
                        stale,
                        idle_since: o.idle_since(r),
                    });
                }
            }
            if let Some(jobs) = o.jobs.current()
                && now - jobs.at <= JOBS_STALE_AFTER
            {
                for job in jobs.value.jobs.iter().filter(|j| j.status == "in_progress") {
                    if let Some(rid) = job.runner_id.filter(|id| *id != 0) {
                        idx.jobs_by_runner
                            .entry((org.clone(), rid))
                            .or_default()
                            .push(job.clone());
                    }
                }
            }
        }
        idx
    }

    fn find(&self, org: &str, name: &str) -> Option<&GhEntry> {
        self.by_name
            .get(&(org.to_string(), name.to_lowercase()))
            .map(|&i| &self.runners[i])
    }

    /// The in-progress job that ran on this runner. A repository runner takes
    /// jobs from its own repository only, and a job's runner name must match
    /// when GitHub gives one. Two matching jobs leave the runner unlinked.
    fn current_job(&self, entry: &GhEntry) -> Option<&GhJob> {
        let mut matching = self
            .jobs_by_runner
            .get(&(entry.org.clone(), entry.runner.id))?
            .iter()
            .filter(|job| ran_on(&entry.runner, job));
        let job = matching.next()?;
        matching.next().is_none().then_some(job)
    }
}

/// Whether an in-progress job ran on this runner. Repository runners share IDs,
/// so the job's repository and, when GitHub gives one, its runner name must agree.
pub(crate) fn ran_on(runner: &GhRunner, job: &GhJob) -> bool {
    job.runner_id == Some(runner.id)
        && takes_jobs_from(runner, &job.repo)
        && job
            .runner_name
            .as_deref()
            .is_none_or(|name| name.eq_ignore_ascii_case(&runner.name))
}

/// A repository runner takes only its own repository's jobs. An organization
/// runner takes jobs from any repository its group allows.
fn takes_jobs_from(runner: &GhRunner, repo: &str) -> bool {
    runner
        .repository
        .as_deref()
        .is_none_or(|repository| repository.eq_ignore_ascii_case(repo))
}

fn connection(
    peer: Option<&TailnetPeer>,
    observation: Option<&MachineObservation>,
    now: DateTime<Utc>,
) -> MachineConnection {
    if let Some(peer) = peer.filter(|p| !p.online) {
        return MachineConnection::Offline {
            last_seen: peer.last_seen,
        };
    }
    let Some(observation) = observation else {
        return MachineConnection::Pending;
    };
    let report = observation.report.last_good();
    let error = observation.report.error();
    match (report, error) {
        (Some(report), None) if now - report.at <= SSH_STALE_AFTER => {
            MachineConnection::Connected { checked_at: report.at }
        }
        (Some(report), error) => MachineConnection::Stale {
            checked_at: report.at,
            reason: error.map_or_else(|| "No recent SSH check.".into(), |e| e.value.clone()),
        },
        (None, Some(error)) => MachineConnection::Error {
            detail: error.value.clone(),
        },
        (None, None) => MachineConnection::Pending,
    }
}

fn runner_view(
    key: String,
    machine_id: Option<&str>,
    gh_entry: Option<&GhEntry>,
    local: Option<(&LocalRunner, DateTime<Utc>, bool)>,
    gh: &GithubIndex,
) -> RunnerView {
    let org = gh_entry.map(|e| e.org.clone());

    let github = gh_entry.map(|e| GithubRunnerFacts {
        id: e.runner.id,
        status: e.runner.status.clone(),
        busy: e.runner.busy,
        labels: e.runner.labels.clone(),
        os: e.runner.os.clone(),
        version: e.runner.version.clone(),
        ephemeral: e.runner.ephemeral,
        as_of: e.at,
        stale: e.stale,
    });
    let local_facts = local.map(|(l, at, stale)| LocalRunnerFacts {
        install_dir: l.path.clone(),
        configured: l.configured,
        service_state: l.service_state.clone(),
        version: l.version.clone(),
        as_of: at,
        stale,
    });

    let current_job = gh_entry.and_then(|e| gh.current_job(e)).map(job_view);

    let gh_fresh = github.as_ref().filter(|g| !g.stale);
    let local_fresh = local_facts.as_ref().filter(|l| !l.stale);
    let mut warnings = Vec::new();

    let activity = match gh_fresh {
        Some(g) if g.status != "online" => RunnerActivity::Offline,
        Some(g) if g.busy => RunnerActivity::Busy {
            since: current_job.as_ref().and_then(|j| j.started_at),
        },
        Some(_) => RunnerActivity::Idle,
        None => RunnerActivity::Unknown,
    };
    if let Some(l) = local_fresh {
        if !l.configured {
            warnings.push("The runner is not configured at its inventory path (no .runner file).".into());
        } else if !crate::desired::model::is_active(&l.service_state) {
            warnings.push(format!("Runner service is {} on the machine.", l.service_state));
        }
    }
    let name = local
        .map(|(l, _, _)| l.name.clone())
        .or_else(|| gh_entry.map(|e| e.runner.name.clone()))
        .unwrap_or_else(|| key.clone());

    RunnerView {
        key,
        name,
        org,
        machine_id: machine_id.map(str::to_string),
        place: None,
        installed: match local_fresh {
            Some(l) if l.configured => Tri::Yes,
            Some(_) => Tri::No,
            None => Tri::Unknown,
        },
        connected: match gh_fresh {
            Some(g) if g.status == "online" => Tri::Yes,
            Some(_) => Tri::No,
            None => Tri::Unknown,
        },
        activity,
        github,
        local: local_facts,
        current_job,
        warnings,
        desired: None,
    }
}

fn job_view(j: &GhJob) -> JobView {
    JobView {
        id: j.id,
        name: j.name.clone(),
        workflow_name: j.workflow_name.clone(),
        repo: j.repo.clone(),
        branch: j.head_branch.clone(),
        started_at: j.started_at,
        html_url: j.html_url.clone(),
        labels: j.labels.clone(),
        pull_request: j.pull_request.clone(),
    }
}

fn queue_view(
    config: &AppConfig,
    obs: &Observations,
    gh: &GithubIndex,
    runners: &[&RunnerView],
    now: DateTime<Utc>,
) -> QueueView {
    let mut view = QueueView {
        complete: true,
        stuck_after_secs: STUCK_AFTER_SECS,
        ..Default::default()
    };
    let coordinator = obs.pools.as_ref().and_then(|p| p.report().last_good());
    let by_key: HashMap<&str, &RunnerView> = runners.iter().map(|r| (r.key.as_str(), *r)).collect();

    for org_cfg in &config.orgs {
        if matches!(org_cfg.repo_scope, RepoScope::None) {
            view.complete = false;
            continue;
        }
        let org = org_cfg.login.to_lowercase();
        if obs.github.get(&org).is_some_and(|o| o.jobs.error().is_some()) {
            view.complete = false;
        }
        let Some(jobs) = obs.github.get(&org).and_then(|o| o.jobs.last_good()) else {
            view.complete = false;
            continue;
        };
        if now - jobs.at > JOBS_STALE_AFTER || jobs.value.truncated {
            view.complete = false;
        }
        // A scope that gained repositories since the last scan has not been read yet.
        if let RepoScope::Selected { repos } = &org_cfg.repo_scope
            && !repos
                .iter()
                .all(|r| jobs.value.repos_scanned.iter().any(|s| s.eq_ignore_ascii_case(r)))
        {
            view.complete = false;
        }
        view.as_of = Some(view.as_of.map_or(jobs.at, |a: DateTime<Utc>| a.min(jobs.at)));
        let runners_known = obs.github.get(&org).is_some_and(|o| o.runners.current().is_some());

        // Unlisted until the coordinator lists it, even before the next scan.
        let missed = coordinator.map(|read| crate::unlisted::missed(&jobs.value, read));
        let unlisted = obs.github.get(&org).map(OrgObservation::unlisted);
        let is_unlisted = |id: &u64| {
            [unlisted, missed.as_ref()]
                .iter()
                .all(|ids| ids.is_some_and(|ids| ids.contains(id)))
        };

        for job in jobs.value.jobs.iter().filter(|j| j.status == "queued") {
            let pool = coordinator.and_then(|read| crate::unlisted::pool_of(job, &read.value.config));
            let by_label: Vec<&GhEntry> = gh
                .runners
                .iter()
                .filter(|r| r.org == org && labels::is_compatible(&job.labels, &r.runner.labels))
                .collect();
            if by_label.is_empty() && pool.is_none() && !labels::targets_self_hosted(&job.labels) {
                view.other_queued += 1;
                continue;
            }
            let compatible: Vec<&GhEntry> = by_label
                .iter()
                .copied()
                .filter(|r| takes_jobs_from(&r.runner, &job.repo))
                .collect();
            let online: Vec<&GhEntry> = compatible
                .iter()
                .copied()
                .filter(|r| !r.stale && r.runner.status == "online")
                .collect();
            let idle: Vec<&GhEntry> = online
                .iter()
                .copied()
                .filter(|r| {
                    !r.runner.busy
                        && by_key
                            .get(r.key.as_str())
                            .is_none_or(|v| !matches!(v.activity, RunnerActivity::Busy { .. }))
                })
                .collect();
            // A runner that went idle after the scan began may have taken this job since.
            // One a scan saw working has no idle time until a later runner list.
            let idle_at_scan = idle
                .iter()
                .any(|r| r.idle_since.is_some_and(|at| at <= jobs.value.started_at));
            let reason = if pool.is_some() {
                is_unlisted(&job.id).then_some(QueueStuckReason::Unlisted)
            } else if !runners_known {
                None
            } else if by_label.is_empty() {
                Some(QueueStuckReason::NoLabelMatch)
            } else if compatible.is_empty() {
                Some(QueueStuckReason::OtherRepository)
            } else if online.is_empty() {
                Some(QueueStuckReason::RunnersOffline)
            } else if idle_at_scan
                && job
                    .created_at
                    .is_some_and(|at| jobs.value.started_at - at > STUCK_AFTER)
            {
                Some(QueueStuckReason::WaitedPastLimit)
            } else {
                None
            };
            view.jobs.push(QueuedJobView {
                org: org.clone(),
                job: job_view(job),
                created_at: job.created_at,
                compatible_runners: compatible.iter().map(|r| r.key.clone()).collect(),
                compatible_online: count_u32(online.len()),
                compatible_idle: count_u32(idle.len()),
                pool: pool.map(str::to_string),
                runners_known,
                stuck: reason.map(|reason| QueueStuck {
                    reason,
                    detail: stuck_detail(reason, job),
                }),
            });
        }
    }
    // Oldest first. Jobs with no creation time go last.
    view.jobs
        .sort_by_key(|q| (q.created_at.is_none(), q.created_at, q.job.id));
    view
}

fn stuck_detail(reason: QueueStuckReason, job: &GhJob) -> String {
    match reason {
        QueueStuckReason::OtherRepository => "Only runners registered to other repositories have its labels.".into(),
        QueueStuckReason::NoLabelMatch => format!("No runner has the labels {}.", job.labels.join(", ")),
        QueueStuckReason::RunnersOffline => "Every runner that matches it is offline or has no recent status.".into(),
        QueueStuckReason::WaitedPastLimit => format!(
            "An idle runner matches it, but it has waited over {} min.",
            STUCK_AFTER.num_minutes()
        ),
        QueueStuckReason::Unlisted => format!(
            "GitHub has held it for over {} min, and the runner-up coordinator doesn't list it.",
            crate::unlisted::UNLISTED_AFTER.num_minutes()
        ),
    }
}

fn summarize(machines: &[MachineView], runners: &[&RunnerView], queue: &QueueView) -> FleetSummary {
    let mut s = FleetSummary {
        machines: count_u32(machines.len()),
        runners: count_u32(runners.len()),
        queued_jobs: count_u32(queue.jobs.len()),
        ..Default::default()
    };
    for m in machines {
        s.hosts_by_kind.add(m.kind);
    }
    s.machines_connected = count_u32(
        machines
            .iter()
            .filter(|m| matches!(m.connection, MachineConnection::Connected { .. }))
            .count(),
    );
    for r in runners {
        match r.activity {
            RunnerActivity::Busy { .. } => {
                s.runners_busy += 1;
                if r.connected == Tri::Yes {
                    s.runners_online += 1;
                }
            }
            RunnerActivity::Idle => {
                if r.connected == Tri::Yes {
                    s.runners_online += 1;
                }
            }
            RunnerActivity::Offline => s.runners_offline += 1,
            RunnerActivity::Unknown => s.runners_unknown += 1,
        }
    }
    s
}

fn org_statuses(config: &AppConfig, obs: &Observations) -> Vec<OrgStatusView> {
    let mut orgs: Vec<OrgStatusView> = config
        .orgs
        .iter()
        .map(|cfg| {
            let o = obs.github.get(&cfg.login.to_lowercase());
            OrgStatusView {
                login: cfg.login.clone(),
                has_token: o.is_none_or(|o| !o.missing_token),
                runners_as_of: o.and_then(|o| o.runners.last_good()).map(|r| r.at),
                jobs_as_of: o.and_then(|o| o.jobs.last_good()).map(|j| j.at),
                repos_scanned: o
                    .and_then(|o| o.jobs.last_good())
                    .map(|j| count_u32(j.value.repos_scanned.len()))
                    .unwrap_or(0),
                repos_skipped_no_workflows: o
                    .and_then(|o| o.jobs.last_good())
                    .map(|j| j.value.repos_without_workflows.clone())
                    .unwrap_or_default(),
                jobs_truncated: o.and_then(|o| o.jobs.last_good()).is_some_and(|j| j.value.truncated),
                job_scan_issues: o
                    .and_then(|o| o.jobs.last_good())
                    .map(|j| j.value.issues.clone())
                    .unwrap_or_default(),
                error: o.and_then(|o| match (o.runners.error(), o.jobs.error()) {
                    (Some(runners), Some(jobs)) => Some(format!("Runners: {} Jobs: {}", runners.value, jobs.value)),
                    (Some(error), None) | (None, Some(error)) => Some(error.value.clone()),
                    (None, None) => None,
                }),
                runners_error: o.and_then(|o| o.runners.error()).map(|e| e.value.clone()),
                jobs_error: o.and_then(|o| o.jobs.error()).map(|e| e.value.clone()),
                rate_limit: o.and_then(|o| o.rate_limit.clone()),
                repo_scope: cfg.repo_scope.clone(),
                auth: cfg.auth,
            }
        })
        .collect();
    orgs.sort_by_key(|o| o.login.to_lowercase());
    orgs
}
