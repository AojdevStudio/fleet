//! The real worker on machine `a`, with short leases where a lost lease would show.

use super::*;
#[cfg(target_os = "macos")]
use std::process::Stdio;

/// Longer than the lease and the requeue margin of `QUICK` together, so an attempt that stops
/// renewing its lease for this long is given up and the job runs again.
const PAST_THE_LEASE: Duration = Duration::from_secs(6);

/// How long a stop may take on a busy machine: 15 s of signals, 5 s for the class probe, and room.
const STOP_LIMIT: Duration = Duration::from_secs(60);

/// The service answers the artifact upload slowly.
#[test]
fn a_slow_artifact_upload_keeps_the_lease() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    let relay = SlowAnswer::start(fleet.port, "/artifacts/0?");
    fleet.start_worker_via("a", &relay.server());
    fleet.wait_ready(&["a"]);
    relay.arm(PAST_THE_LEASE);
    let write = ["sh", "-c", "echo ok > answer"];
    let mut submit = vec!["--no-source", "--class", "work", "--artifact", "answer", "--"];
    submit.extend(write);
    let job = fleet.submit(&submit);
    let (code, view) = fleet.wait(job);
    assert_eq!(code, 0, "{view}");
    assert_eq!(view["attempt"], format!("{job}.1"), "the job ran twice: {view}");
    let out = fleet.path("returned");
    let fetched = fleet.fleet(
        fleet.root.path(),
        &["artifacts", &job.to_string(), "--out", out.to_str().unwrap()],
    );
    assert!(fetched.status.success(), "{}", String::from_utf8_lossy(&fetched.stderr));
    let returned = std::fs::read_to_string(out.join(job.to_string()).join("answer")).unwrap();
    assert_eq!(returned, "ok\n");
}

/// A cancel during a slow upload ends the attempt at once, and cleanly.
#[test]
fn a_cancel_during_a_slow_upload_does_not_wait_for_it() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    let relay = SlowAnswer::start(fleet.port, "/artifacts/0?");
    fleet.start_worker_via("a", &relay.server());
    fleet.wait_ready(&["a"]);
    relay.arm(Duration::from_secs(600));
    let job = fleet.submit(&[
        "--no-source",
        "--class",
        "work",
        "--artifact",
        "answer",
        "--",
        "touch",
        "answer",
    ]);
    let uploaded = fleet
        .path("service-data")
        .join("artifacts")
        .join(format!("{job}.1"))
        .join("0");
    wait_until("the upload to arrive", STOP_LIMIT, || uploaded.exists());
    fleet.json(&["cancel", &job.to_string()]);
    wait_until("the attempt to be gone", STOP_LIMIT, || {
        fleet.capacity("a")["reservations"] == json!([])
    });
    assert_eq!(fleet.quarantined("a"), [""; 0]);
    let folder = fleet.path("worker-a").join("jobs").join(format!("{job}.1"));
    assert!(!folder.exists(), "the job folder is still there");
}

/// Git takes long to remove the worktree.
#[test]
fn a_slow_cleanup_keeps_the_lease() {
    let mut fleet = configure(QUICK);
    let work = repository(&fleet);
    fleet.start_service();
    start_with_a_slow_git(&mut fleet, PAST_THE_LEASE);
    submit_from(&fleet, &work, "true");
    let (code, view) = fleet.wait(1);
    assert_eq!(code, 0, "{view}");
    assert_eq!(view["attempt"], "1.1", "the job ran twice: {view}");
    assert_eq!(fleet.quarantined("a"), [""; 0]);
}

/// Starts worker `a` with a git that takes `delay` to remove a worktree. It creates the file
/// `removing` when it begins.
fn start_with_a_slow_git(fleet: &mut Fleet, delay: Duration) {
    let found = Command::new("sh").args(["-c", "command -v git"]).output().unwrap();
    let real = String::from_utf8(found.stdout).unwrap();
    let bin = fleet.path("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in *'worktree remove'*) touch {}; sleep {};; esac\nexec {} \"$@\"\n",
        fleet.path("removing").display(),
        delay.as_secs(),
        real.trim()
    );
    executable(&bin.join("git"), &script);
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let server = fleet.server();
    fleet.start_worker_with("a", &server, &[("PATH", &path)]);
    fleet.wait_ready(&["a"]);
}

/// Submits a shell command with the source in `work`.
fn submit_from(fleet: &Fleet, work: &Path, script: &str) {
    let submit = ["submit", "--json", "--trust", "trusted", "--class", "work", "--"];
    let submitted = fleet.fleet(work, &[&submit[..], &["sh", "-c", script]].concat());
    let said = String::from_utf8_lossy(&submitted.stderr);
    assert!(submitted.status.success(), "{said}");
}

/// The command has ended, and what follows takes long: the upload of an artifact, the removal of
/// the worktree, or a child that the command left. The service is away for longer than the lease
/// meanwhile. It still knows the attempt when it is back, so the job runs once.
/// `a_job_stopped_for_its_lease_runs_again` is the same outage while the command runs.
#[test]
fn an_outage_after_the_command_ended_does_not_run_the_job_again() {
    // The outage, then the lease and the margin that the restarted service allows, and room.
    let long = Duration::from_secs(12);
    for phase in ["upload", "cleanup", "child"] {
        let mut fleet = configure(QUICK);
        let work = repository(&fleet);
        fleet.start_service();
        let relay = SlowAnswer::start(fleet.port, "/artifacts/0?");
        let count = format!("echo run >> {}", fleet.path("runs").display());
        let (no_source, begun) = (["--no-source", "--class", "work"], fleet.path("begun"));
        let begun = match phase {
            "upload" => {
                fleet.start_worker_via("a", &relay.server());
                fleet.wait_ready(&["a"]);
                relay.arm(long);
                let script = format!("{count}; echo ok > answer");
                fleet.submit(&[&no_source[..], &["--artifact", "answer", "--", "sh", "-c", &script]].concat());
                fleet.path("service-data").join("artifacts/1.1/0")
            }
            "cleanup" => {
                start_with_a_slow_git(&mut fleet, long);
                submit_from(&fleet, &work, &count);
                fleet.path("removing")
            }
            _ => {
                fleet.start_worker("a");
                fleet.wait_ready(&["a"]);
                let child = format!("sleep {} > /dev/null 2>&1 &", long.as_secs());
                let script = format!("{count}; {child} touch {}", begun.display());
                fleet.submit(&[&no_source[..], &["--", "sh", "-c", &script]].concat());
                begun
            }
        };
        wait_until(phase, STOP_LIMIT, || begun.exists());
        std::thread::sleep(Duration::from_millis(500));
        fleet.stop_service();
        std::thread::sleep(Duration::from_millis(2500));
        fleet.start_service();
        let (code, view) = fleet.wait(1);
        assert_eq!(code, 0, "{phase}: {view}");
        assert_eq!(view["attempt"], "1.1", "the job ran twice after its {phase}: {view}");
        assert_eq!(std::fs::read_to_string(fleet.path("runs")).unwrap(), "run\n", "{phase}");
        assert_eq!(fleet.quarantined("a"), [""; 0], "{phase}");
    }
}

/// A repository with one pushed commit.
fn repository(fleet: &Fleet) -> std::path::PathBuf {
    let (remote, work) = (fleet.path("remote.git"), fleet.path("work"));
    let root = fleet.root.path();
    git(root, &["init", "-q", "--bare", "-b", "main", remote.to_str().unwrap()]);
    git(root, &["init", "-q", "-b", "main", work.to_str().unwrap()]);
    std::fs::write(work.join("a.txt"), "committed\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "first"]);
    git(&work, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&work, &["push", "-q", "origin", "main"]);
    work
}

fn executable(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A fleet whose class `probed` finds the file `held`, as a class that starts simulators finds a
/// booted one. No process of the job shows that it is still there.
fn probing(policy: &str) -> (Fleet, std::path::PathBuf) {
    let fleet = configure(policy);
    let held = fleet.path("held");
    let classes = std::fs::read_to_string(fleet.path("classes.toml")).unwrap();
    let probe = format!(
        "probe = [\"sh\", \"-c\", \"if test -e {}; then echo held; fi\"]",
        held.display()
    );
    let lines = classes
        .lines()
        .map(|line| if line.starts_with("probe =") { &probe } else { line });
    std::fs::write(fleet.path("classes.toml"), lines.collect::<Vec<_>>().join("\n")).unwrap();
    (fleet, held)
}

/// A job is cancelled while its command runs, or after its command ended and only the
/// resource is left. What the class probe still finds after the stop is a failed cleanup.
#[test]
fn a_stop_that_leaves_a_resource_behind_holds_the_machine() {
    for after in ["; sleep 600", ""] {
        let (mut fleet, held) = probing(STEADY);
        fleet.start_service();
        fleet.start_worker("a");
        fleet.wait_ready(&["a"]);
        let script = format!("touch {}{after}", held.display());
        let job = fleet.submit(&["--no-source", "--class", "probed", "--", "sh", "-c", &script]);
        let attempt = fleet.running_attempt(job);
        wait_until("the resource", STOP_LIMIT, || held.exists());
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(state(&fleet.status(job)), "running");
        fleet.json(&["cancel", &job.to_string()]);
        wait_until("the quarantine", STOP_LIMIT, || !fleet.quarantined("a").is_empty());
        fleet.assert_held("a", &attempt);
    }
}

/// The honest case of the test above: the stop takes the resource with it, a moment late.
#[test]
fn a_stop_that_leaves_nothing_behind_frees_the_machine() {
    let (mut fleet, held) = probing(STEADY);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let script = format!("touch {}; sleep 600", held.display());
    let job = fleet.submit(&["--no-source", "--class", "probed", "--", "sh", "-c", &script]);
    fleet.running_attempt(job);
    wait_until("the resource", STOP_LIMIT, || held.exists());
    fleet.json(&["cancel", &job.to_string()]);
    std::thread::sleep(Duration::from_secs(1));
    std::fs::remove_file(&held).unwrap();
    wait_until("the attempt to be gone", STOP_LIMIT, || {
        fleet.capacity("a")["reservations"] == json!([])
    });
    assert_eq!(fleet.quarantined("a"), [""; 0]);
}

/// The trace of `FleetQuarantineBlindStop.cfg`: assign, start, expire, finish with something left.
/// The service is away until the worker stops the attempt for its lease, and gives the attempt up
/// when it is back. The late report still holds the machine.
#[test]
fn trace_blind_stop() {
    // With almost no margin the service gives up long before the worker is done looking.
    let (mut fleet, held) = probing(&QUICK.replace("requeue_margin_ms = 3000", "requeue_margin_ms = 100"));
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let script = format!("touch {}; sleep 600", held.display());
    let job = fleet.submit(&["--no-source", "--class", "probed", "--", "sh", "-c", &script]);
    let attempt = fleet.running_attempt(job);
    wait_until("the resource", STOP_LIMIT, || held.exists());
    fleet.stop_service();
    std::thread::sleep(Duration::from_millis(2500));
    fleet.start_service();
    wait_until("the quarantine", STOP_LIMIT, || {
        fleet.quarantined("a") == [attempt.as_str()]
    });
    let view = fleet.status(job);
    assert_ne!(
        view["attempt"],
        attempt.as_str(),
        "the attempt was never given up: {view}"
    );
    fleet.json(&["cancel", &job.to_string()]);
}

/// The same for an attempt that an earlier run of the worker started. The new worker stops its
/// process, and must still know what the class probe has to look for. When it cannot read that, it
/// cannot call the stop clean.
#[test]
fn a_stop_after_a_worker_restart_checks_the_resource_too() {
    for readable in [true, false] {
        let (mut fleet, held) = probing(QUICK);
        fleet.start_service();
        fleet.start_worker("a");
        fleet.wait_ready(&["a"]);
        let script = format!("touch {}; sleep 600", held.display());
        let job = fleet.submit(&["--no-source", "--class", "probed", "--", "sh", "-c", &script]);
        let attempt = fleet.running_attempt(job);
        wait_until("the resource", STOP_LIMIT, || held.exists());
        fleet.kill_worker("a");
        fleet.json(&["cancel", &job.to_string()]);
        if !readable {
            std::fs::remove_file(&held).unwrap();
            let record = fleet.path("worker-a").join("started").join(format!("{attempt}.json"));
            std::fs::write(record, "half a rec").unwrap();
        }
        fleet.start_worker("a");
        wait_until("the quarantine", STOP_LIMIT, || !fleet.quarantined("a").is_empty());
        fleet.assert_held("a", &attempt);
    }
}

/// On macOS a command that closes the marker file and leaves the job folder cannot be
/// found, so the stop never ends it. The worker says so instead of waiting for the command.
#[cfg(target_os = "macos")]
#[test]
fn a_command_that_outlives_its_stop_holds_the_machine() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let hidden = fleet.path("hidden");
    let script = format!(
        "use POSIX; chdir q{{/}}; POSIX::close($_) for (0..255); open my $f, q{{>}}, q{{{}}}; print $f $$; close $f; sleep 600;",
        hidden.display()
    );
    let job = fleet.submit(&["--no-source", "--class", "work", "--", "perl", "-e", &script]);
    let attempt = fleet.running_attempt(job);
    wait_until("the command to hide", STOP_LIMIT, || {
        std::fs::read_to_string(&hidden).is_ok_and(|pid| !pid.is_empty())
    });
    fleet.json(&["cancel", &job.to_string()]);
    let start = std::time::Instant::now();
    while fleet.quarantined("a").is_empty() && start.elapsed() < STOP_LIMIT {
        std::thread::sleep(Duration::from_millis(100));
    }
    let pid = std::fs::read_to_string(&hidden).unwrap();
    let ended = Command::new("kill").arg(&pid).stderr(Stdio::null()).status().unwrap();
    assert!(ended.success(), "the command had already ended");
    fleet.assert_held("a", &attempt);
}

/// Ends a process group when the test is over, also when it failed.
#[cfg(target_os = "macos")]
struct Group(String);

#[cfg(target_os = "macos")]
impl Drop for Group {
    fn drop(&mut self) {
        let group = format!("-{}", self.0);
        let _ = Command::new("kill")
            .args(["-9", "--", &group])
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(target_os = "macos")]
fn alive(pid: &str) -> bool {
    let asked = Command::new("kill").args(["-0", pid]).stderr(Stdio::null()).status();
    asked.unwrap().success()
}

/// `top` belongs to root and runs as root for whoever starts it. The worker may signal it, and may
/// not look into it.
#[cfg(target_os = "macos")]
const TOP: &str = "/usr/bin/top -l 0 -s 60 < /dev/null > /dev/null 2>&1";

/// The kernel does not tell which files `top` holds open. That is not an empty answer: the worker
/// still knows that the job started it, and a stop ends it. So it does when the command itself is
/// long over, and when an earlier run of the worker started the job.
#[cfg(target_os = "macos")]
#[test]
fn a_stop_ends_a_child_that_the_worker_cannot_look_into() {
    for (after, restarted) in [("sleep 600", false), ("exit 0", false), ("exit 0", true)] {
        let mut fleet = configure(STEADY);
        fleet.start_service();
        fleet.start_worker("a");
        fleet.wait_ready(&["a"]);
        let note = fleet.path("child");
        let script = format!("{TOP} & echo $$ $! > {}; {after}", note.display());
        let job = fleet.submit(&["--no-source", "--class", "work", "--", "sh", "-c", &script]);
        wait_until("the child", STOP_LIMIT, || {
            std::fs::read_to_string(&note).is_ok_and(|text| text.ends_with('\n'))
        });
        let pids = std::fs::read_to_string(&note).unwrap();
        let (group, child) = pids.trim().split_once(' ').unwrap();
        let _group = Group(group.to_owned());
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(
            state(&fleet.status(job)),
            "running",
            "{after}: the child is still there"
        );
        if restarted {
            fleet.kill_worker("a");
        }
        fleet.json(&["cancel", &job.to_string()]);
        if restarted {
            fleet.start_worker("a");
        }
        wait_until("the attempt to be over", STOP_LIMIT, || {
            let entry = fleet.capacity("a");
            entry["reservations"] == json!([]) || entry["quarantines"] != json!([])
        });
        assert!(!alive(child), "{after}: the stop is over, and the child lives");
        assert_eq!(fleet.quarantined("a"), [""; 0]);
    }
}

/// The same child under a parent that starts it again whenever it ends, and that the worker cannot
/// find. What cannot be looked into and is there until the stop gives up is a failed cleanup.
#[cfg(target_os = "macos")]
#[test]
fn a_child_that_the_worker_cannot_look_into_and_cannot_end_holds_the_machine() {
    let mut fleet = configure(STEADY);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let note = fleet.path("group");
    let respawn = format!("use POSIX; chdir q{{/}}; POSIX::close($_) for (0..255); while (1) {{ system q{{{TOP}}}; }}");
    let script = format!("perl -e '{respawn}' & echo $$ > {}; sleep 600", note.display());
    let job = fleet.submit(&["--no-source", "--class", "work", "--", "sh", "-c", &script]);
    let attempt = fleet.running_attempt(job);
    wait_until("the group", STOP_LIMIT, || {
        std::fs::read_to_string(&note).is_ok_and(|text| text.ends_with('\n'))
    });
    let _group = Group(std::fs::read_to_string(&note).unwrap().trim().to_owned());
    std::thread::sleep(Duration::from_secs(1));
    fleet.json(&["cancel", &job.to_string()]);
    wait_until("the attempt to be over", STOP_LIMIT, || {
        let entry = fleet.capacity("a");
        entry["reservations"] == json!([]) || entry["quarantines"] != json!([])
    });
    fleet.assert_held("a", &attempt);
}

/// A process that the worker cannot look into and that no attempt started is nobody's leftover.
/// Every machine has some. Jobs end beside it, and stops are clean.
#[cfg(target_os = "macos")]
#[test]
fn a_foreign_process_that_the_worker_cannot_look_into_does_not_matter() {
    let mut fleet = configure(STEADY);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let stopped = fleet.submit(&["--no-source", "--class", "work", "--", "sleep", "600"]);
    fleet.running_attempt(stopped);
    let mut stranger = Command::new("sh").args(["-c", &format!("exec {TOP}")]).spawn().unwrap();
    let ended = fleet.submit(&["--no-source", "--class", "work", "--", "sleep", "1"]);
    let (code, view) = fleet.wait(ended);
    fleet.json(&["cancel", &stopped.to_string()]);
    wait_until("the machine to be free", STOP_LIMIT, || {
        fleet.capacity("a")["reservations"] == json!([])
    });
    let gone = stranger.try_wait().unwrap();
    stranger.kill().unwrap();
    stranger.wait().unwrap();
    assert_eq!(code, 0, "{view}");
    assert!(gone.is_none(), "the stranger ended: {gone:?}");
    assert_eq!(fleet.quarantined("a"), [""; 0]);
}

/// The bundle of the first job is gone before the worker fetches it, so there is no
/// cache, no worktree and no folder to clean up.
#[test]
fn a_bundle_that_never_arrives_leaves_nothing_to_quarantine() {
    let mut fleet = configure(STEADY);
    fleet.start_service();
    let commit = "a".repeat(40);
    let bundle = fleet
        .path("service-data")
        .join("bundles")
        .join(format!("{commit}.bundle"));
    std::fs::write(&bundle, "not a bundle").unwrap();
    let spec = json!({
        "key": "gone", "class": "work", "trust": "trusted", "command": ["true"], "project": null,
        "source": { "commit": commit, "tree": "b".repeat(40), "repo": fleet.path("remote.git"), "bundle": 12 },
        "submitter": { "who": "test", "machine": "a" }, "retry": "idempotent", "priority": 0,
        "demand_override": null, "artifacts": [],
    });
    let (status, answer) = fleet.post("/jobs", "test-token", &json!({ "spec": spec }));
    assert_eq!(status, 200, "{answer}");
    std::fs::remove_file(&bundle).unwrap();
    fleet.start_worker("a");
    let (code, view) = fleet.wait(1);
    assert_eq!(code, 75, "{view}");
    assert_eq!(view["machine"], "a", "{view}");
    assert_eq!(fleet.quarantined("a"), [""; 0]);
    wait_until("the reservation to end", STOP_LIMIT, || {
        fleet.capacity("a")["reservations"] == json!([])
    });
    assert!(!fleet.path("worker-a").join("cache").exists());
}
