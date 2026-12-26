//! Pool jobs GitHub holds that the runner-up coordinator doesn't list.
//!
//! Jobs wait in a full pool and in a broken one. The coordinator's own list tells them apart: in a
//! full pool it lists every waiting job, and in a broken one it never heard of some. Free places
//! don't tell, because the coordinator can lose one repository's jobs while others fill the pool.
//!
//! A job is unlisted when two coordinator reads in a row don't show it waiting, starting or
//! running, each at least [`UNLISTED_AFTER`] after GitHub created it, and a job scan that began
//! after both reads still finds it queued. Without that later scan, a job that ran and finished
//! would look the same.
//!
//! The coordinator prints a job's repository, pool and name, but no ID. Each entry stands for one
//! run's job, so an old entry with the same repository, pool and name can hide one unlisted job. A
//! job the coordinator lists but never places isn't found here.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::Duration;

use crate::model::{GhJob, JobScan, Timed};
use crate::runner_up::{ConfigFacts, PoolsReport, place_id};

/// How long GitHub holds a job before a coordinator read should list it.
pub const UNLISTED_AFTER: Duration = Duration::minutes(10);

/// The coordinator's pool a job asks for.
pub fn pool_of<'a>(job: &GhJob, config: &'a ConfigFacts) -> Option<&'a str> {
    let asks = |pool: &&String| job.labels.iter().any(|l| l.eq_ignore_ascii_case(pool));
    config.pools.iter().find(asks).map(String::as_str)
}

/// The scan's queued jobs that the last two coordinator reads before it both missed, by ID.
/// `reads` are the good reads, oldest first.
pub fn unlisted<'a>(scan: &JobScan, reads: impl DoubleEndedIterator<Item = &'a Timed<PoolsReport>>) -> BTreeSet<u64> {
    let mut before = reads.rev().filter(|r| r.at <= scan.started_at);
    match (before.next(), before.next()) {
        (Some(last), Some(previous)) => &missed(scan, last) & &missed(scan, previous),
        _ => BTreeSet::new(),
    }
}

/// The scan's queued jobs that one coordinator read should list and doesn't, by ID.
pub fn missed(scan: &JobScan, read: &Timed<PoolsReport>) -> BTreeSet<u64> {
    let mut entries = entries(scan, &read.value);
    let mut due: Vec<(&GhJob, &str)> = scan
        .jobs
        .iter()
        .filter(|j| j.status == "queued" && j.created_at.is_some_and(|at| read.at - at >= UNLISTED_AFTER))
        .filter_map(|j| Some((j, pool_of(j, &read.value.config)?)))
        .collect();
    due.sort_by_key(|(j, _)| (j.created_at, j.id));
    // The coordinator keeps one entry for a run's jobs with the same name.
    let mut seen: HashMap<(&str, u64, &str, &str), bool> = HashMap::new();
    due.into_iter()
        .filter(|(job, pool)| {
            !*seen.entry((&job.repo, job.run_id, &job.name, pool)).or_insert_with(|| {
                let entry = entries.iter().position(|e| e.fits(job, pool));
                entry.map(|at| entries.remove(at)).is_some()
            })
        })
        .map(|(job, _)| job.id)
        .collect()
}

/// One job in the coordinator's status.
struct Entry<'a> {
    repo: &'a str,
    name: String,
    pools: &'a [String],
}

impl Entry<'_> {
    fn fits(&self, job: &GhJob, pool: &str) -> bool {
        self.repo.eq_ignore_ascii_case(&job.repo) && self.name == job.name && self.pools.iter().any(|p| p == pool)
    }
}

/// The jobs a read lists as waiting, starting or running, without the places that GitHub says run
/// another job: a queued job can't be the one in progress there.
fn entries<'a>(scan: &JobScan, report: &'a PoolsReport) -> Vec<Entry<'a>> {
    let status = &report.status;
    let working: HashSet<&str> = scan
        .jobs
        .iter()
        .filter(|j| j.status == "in_progress")
        .filter_map(|j| place_id(j.runner_name.as_deref()?))
        // A starting job has its own line, so its place would count it twice.
        .chain(status.starting.iter().filter_map(|j| j.place.as_deref()))
        .collect();
    let queued = status.waiting.iter().chain(&status.starting).filter_map(|j| {
        Some(Entry {
            repo: j.repo.as_deref()?,
            name: j.name.clone(),
            pools: std::slice::from_ref(&j.pool),
        })
    });
    let running = status.places.iter().filter(|p| !working.contains(p.id.as_str()));
    let running = running.filter_map(|p| {
        let (repo, name) = p.job()?;
        let (_, _, pools) = report.config.places.get(&p.id)?;
        Some(Entry { repo, name, pools })
    });
    // Waiting and starting lines name one pool, so they are matched before places that serve more.
    queued.chain(running).collect()
}

#[cfg(test)]
#[path = "unlisted_tests.rs"]
mod tests;
