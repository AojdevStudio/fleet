//! A coordinator that hears of every job never leaves one unlisted, however reads and scans fall.

use chrono::{DateTime, TimeZone, Utc};
use proptest::prelude::*;

use super::*;
use crate::model::JobPullRequest;
use crate::runner_up::{PoolJob, parse_config, parse_status};

const POOL: &str = "central-linux";
const PLACES: usize = 3;

fn at(second: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap() + Duration::seconds(second)
}

/// One job's life, in seconds. The names repeat across runs, as they do in CI.
#[derive(Debug, Clone)]
struct Life {
    created: i64,
    /// Seconds from creation until the coordinator lists it. Under the ten minutes.
    heard: i64,
    runs_for: i64,
    name: u8,
}

/// Where a job is at one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placed {
    started: i64,
    ended: i64,
    place: usize,
}

/// Places the jobs in the order the coordinator hears of them, each when a place is free.
fn schedule(jobs: &[Life]) -> Vec<Placed> {
    let mut order: Vec<usize> = (0..jobs.len()).collect();
    order.sort_by_key(|&n| jobs[n].created + jobs[n].heard);
    let mut free = [i64::MIN; PLACES];
    let mut placed = vec![
        Placed {
            started: 0,
            ended: 0,
            place: 0
        };
        jobs.len()
    ];
    for n in order {
        let place = (0..PLACES).min_by_key(|&p| free[p]).unwrap();
        let started = free[place].max(jobs[n].created + jobs[n].heard);
        free[place] = started + jobs[n].runs_for;
        placed[n] = Placed {
            started,
            ended: free[place],
            place,
        };
    }
    placed
}

fn name(job: &Life) -> String {
    format!("test \"{}\" \\ ü", job.name)
}

fn github(jobs: &[Life], placed: &[Placed], now: i64) -> JobScan {
    let jobs = jobs
        .iter()
        .zip(placed)
        .enumerate()
        .filter(|(_, (job, _))| job.created <= now);
    let jobs = jobs.filter(|(_, (_, p))| now < p.ended).map(|(n, (job, p))| {
        let running = p.started <= now;
        GhJob {
            id: n as u64,
            run_id: n as u64,
            repo: "acme/web".into(),
            name: name(job),
            workflow_name: None,
            status: if running { "in_progress" } else { "queued" }.into(),
            labels: vec![POOL.into()],
            runner_id: None,
            runner_name: running.then(|| format!("runner-up-box-{}-{n}", p.place)),
            created_at: Some(at(job.created)),
            started_at: None,
            html_url: None,
            head_branch: None,
            pull_request: JobPullRequest::None,
        }
    });
    JobScan {
        started_at: at(now),
        jobs: jobs.collect(),
        ..Default::default()
    }
}

/// What the coordinator prints, in its own words, so the parser is part of what is checked.
/// `hears` leaves out the jobs it never heard of.
fn coordinator(jobs: &[Life], placed: &[Placed], now: i64, hears: impl Fn(usize) -> bool) -> Timed<PoolsReport> {
    let quoted = |job: &Life| serde_json::to_string(&name(job)).unwrap();
    let mut text = String::new();
    for place in 0..PLACES {
        let on_it = |(n, p): &(usize, &Placed)| p.place == place && p.started <= now && now < p.ended && hears(*n);
        let state = placed.iter().enumerate().find(on_it).map_or("free".into(), |(n, _)| {
            format!("busy (job): acme/web {} running", quoted(&jobs[n]))
        });
        text += &format!("place box-{place} on box (docker, 2 cores, 4096 MB) {state}\n");
    }
    for (n, (job, p)) in jobs.iter().zip(placed).enumerate() {
        if hears(n) && job.created + job.heard <= now && now < p.started {
            text += &format!("waiting acme/web {POOL} {} since 2026-10-03T12:00:00Z\n", quoted(job));
        }
    }
    let places: Vec<_> = (0..PLACES)
        .map(|n| serde_json::json!({"id": format!("box-{n}"), "provider": "docker", "pools": [POOL]}))
        .collect();
    let config = serde_json::json!({"pools": [{"label": POOL}], "machines": [{"name": "box", "places": places}]});
    Timed::new(
        at(now),
        PoolsReport {
            status: parse_status(&text),
            config: parse_config(&config.to_string()).unwrap(),
            tart: None,
        },
    )
}

fn lives() -> impl Strategy<Value = Vec<Life>> {
    let life = (0..3000i64, 0..590i64, 5..1500i64, 0..3u8).prop_map(|(created, heard, runs_for, name)| Life {
        created,
        heard,
        runs_for,
        name,
    });
    prop::collection::vec(life, 1..24)
}

/// Coordinator reads and one scan, at any spacing, with some reads landing after the scan began.
fn moments() -> impl Strategy<Value = (Vec<i64>, i64)> {
    (prop::collection::vec(1..400i64, 2..12), 0..4000i64).prop_map(|(gaps, scan)| {
        let reads = gaps.iter().scan(0, |t, gap| {
            *t += gap;
            Some(*t)
        });
        (reads.collect(), scan)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// A full pool, or any pool whose coordinator hears of its jobs, never has an unlisted job.
    #[test]
    fn a_coordinator_that_hears_every_job_leaves_none_unlisted(jobs in lives(), (reads, scan) in moments()) {
        let placed = schedule(&jobs);
        let reads: Vec<_> = reads.iter().map(|&t| coordinator(&jobs, &placed, t, |_| true)).collect();
        let held = github(&jobs, &placed, scan);
        prop_assert_eq!(unlisted(&held, reads.iter()), BTreeSet::new());
    }

    /// A job nobody heard of is found once two reads and a later scan saw it past ten minutes,
    /// and never before, whatever the other jobs do. Its name is its own.
    #[test]
    fn a_job_the_coordinator_never_heard_of_is_found_after_two_reads(jobs in lives(), (reads, scan) in moments(), created in 0..2000i64) {
        let mut jobs = jobs;
        let mut placed = schedule(&jobs);
        let lost = jobs.len();
        jobs.push(Life { created, heard: 0, runs_for: 1, name: 9 });
        placed.push(Placed { started: i64::MAX, ended: i64::MAX, place: PLACES });
        let good: Vec<_> = reads.iter().map(|&t| coordinator(&jobs, &placed, t, |n| n != lost)).collect();
        let held = github(&jobs, &placed, scan);
        let due = reads.iter().filter(|&&t| t <= scan && t - created >= UNLISTED_AFTER.num_seconds()).count();
        let expected: BTreeSet<u64> = (due >= 2).then_some(lost as u64).into_iter().collect();
        prop_assert_eq!(unlisted(&held, good.iter()), expected);
    }
}

fn queued(id: u64, run: u64, name: &str) -> GhJob {
    let life = Life {
        created: 0,
        heard: 0,
        runs_for: 1,
        name: 0,
    };
    let unplaced = Placed {
        started: i64::MAX,
        ended: i64::MAX,
        place: 0,
    };
    let mut job = github(&[life], &[unplaced], 0).jobs.remove(0);
    (job.id, job.run_id, job.name) = (id, run, name.into());
    job
}

/// The coordinator keeps one entry for a run's jobs with one name, and one for each run.
#[test]
fn an_entry_stands_for_one_runs_job() {
    let scan = JobScan {
        started_at: at(900),
        jobs: vec![queued(1, 1, "build"), queued(2, 1, "build"), queued(3, 2, "build")],
        ..Default::default()
    };
    let mut read = coordinator(&[], &[], 800, |_| true);
    let entry = PoolJob {
        repo: Some("Acme/Web".into()),
        pool: POOL.into(),
        name: "build".into(),
        place: None,
    };
    read.value.status.waiting = vec![entry.clone()];
    assert_eq!(missed(&scan, &read), BTreeSet::from([3]));
    read.value.status.waiting.push(entry.clone());
    assert_eq!(missed(&scan, &read), BTreeSet::new());

    // A starting job and its place are one entry, not two.
    let starting = PoolJob {
        place: Some("box-0".into()),
        ..entry
    };
    read.value.status.waiting.clear();
    read.value.status.starting = vec![starting];
    read.value.status.places[0].detail = "busy (job): acme/web \"build\" waiting for its job".into();
    assert_eq!(missed(&scan, &read), BTreeSet::from([3]));
}
