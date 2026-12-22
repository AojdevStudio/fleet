//! The test plays the workers of machines `a` and `b`. Machine `a` is faster, so it is chosen
//! whenever it may take a job.

use super::*;

/// Nothing goes stale or loses its lease while the test talks.
const PATIENT: &str = "
stale_after_ms = 60000
lease_ms = 120000
requeue_margin_ms = 1000
start_within_ms = 60000
aging_interval_ms = 60000
hold_after_ms = 600000
near_best_percent = 20
tick_ms = 100
observe_every_ms = 300
heartbeat_every_ms = 500
";

const REASON: &str = "The job folder is locked.";

fn failed() -> Value {
    json!({ "failed": { "reason": REASON } })
}

/// The service with both machines idle.
fn start(policy: &str) -> Fleet {
    let mut fleet = configure(policy);
    fleet.start_service();
    observe(&fleet, "a", &[]);
    observe(&fleet, "b", &[]);
    fleet
}

fn observe(fleet: &Fleet, machine: &str, live: &[&str]) {
    let reading = json!({
        "load_per_core": 1, "busy": 0, "memory_total": 16384, "memory_available": 16000,
        "swap_used": 0, "pressure": "normal", "disk_free": { "/": 50000 },
        "fleet_usage": { "cpu": 0, "memory": 0 }, "live": live,
    });
    let token = format!("worker-{machine}-token");
    let (status, answer) = fleet.post(&format!("/workers/{machine}/observe"), &token, &reading);
    assert_eq!(status, 204, "{answer}");
}

fn begin(fleet: &Fleet, machine: &str, attempt: &str) {
    let token = format!("worker-{machine}-token");
    let (status, answer) = fleet.post(&format!("/attempts/{attempt}/started"), &token, &json!(null));
    assert_eq!(status, 200, "{answer}");
    assert!(answer["run"].is_object(), "{answer}");
}

fn finish(fleet: &Fleet, machine: &str, attempt: &str, exit: &Value, cleanup: &Value) {
    let token = format!("worker-{machine}-token");
    let body = json!({ "exit": exit, "cleanup": cleanup });
    let (status, answer) = fleet.post(&format!("/attempts/{attempt}/finished"), &token, &body);
    assert_eq!(status, 200, "{answer}");
}

/// Submits a job that must be assigned to `a`, and returns the attempt.
fn assigned_to_a(fleet: &Fleet) -> (u64, String) {
    let job = submit(fleet);
    let view = fleet.status(job);
    assert_eq!(state(&view), "leased", "{view}");
    assert_eq!(view["machine"], "a", "{view}");
    (job, view["attempt"].as_str().unwrap().to_owned())
}

fn submit(fleet: &Fleet) -> u64 {
    fleet.submit(&["--no-source", "--class", "work", "--", "true"])
}

/// `attempt` left something on `a`. No job goes there until an operator clears the quarantine,
/// and nothing a worker says clears it.
fn assert_only_an_operator_frees_a(fleet: &Fleet, attempt: &str) {
    fleet.assert_held("a", attempt);
    let elsewhere = submit(fleet);
    let next = fleet.status(elsewhere);
    assert_eq!(next["machine"], "b", "{next}");
    fleet.json(&["cancel", &elsewhere.to_string()]);
    finish(fleet, "a", attempt, &json!("not-started"), &json!("clean"));
    observe(fleet, "a", &[]);
    fleet.assert_held("a", attempt);

    let (status, answer) = fleet.clear("a", attempt);
    assert_eq!(status, 200, "{answer}");
    assert_eq!(fleet.capacity("a")["reservations"], json!([]));
    let next = fleet.status(submit(fleet));
    assert_eq!(next["machine"], "a", "{next}");
}

/// The same history with a clean report: nothing is held, and `a` takes the next job.
fn assert_a_is_free(fleet: &Fleet, attempt: &str) {
    assert_eq!(fleet.quarantined("a"), [""; 0]);
    let held = fleet.capacity("a")["reservations"].clone();
    assert!(!held.as_array().unwrap().contains(&json!(attempt)), "{held}");
}

/// The job is cancelled while the worker prepares its folder.
#[test]
fn a_failed_cleanup_after_a_cancel_during_preparation_holds_the_machine() {
    for cleanup in [failed(), json!("clean")] {
        let fleet = start(PATIENT);
        let (job, attempt) = assigned_to_a(&fleet);
        fleet.json(&["cancel", &job.to_string()]);
        finish(&fleet, "a", &attempt, &json!("not-started"), &cleanup);
        if cleanup == failed() {
            assert_only_an_operator_frees_a(&fleet, &attempt);
        } else {
            assert_a_is_free(&fleet, &attempt);
        }
    }
}

/// The preparation takes longer than the scheduler waits for a start.
#[test]
fn a_failed_cleanup_after_the_start_ran_out_holds_the_machine() {
    let hasty = PATIENT.replace("start_within_ms = 60000", "start_within_ms = 1500");
    for cleanup in [failed(), json!("clean")] {
        let fleet = start(&hasty);
        let (job, attempt) = assigned_to_a(&fleet);
        // The retry goes to `a` again. Cancelling it leaves the first attempt alone there.
        wait_until("the attempt to be given up", Duration::from_secs(60), || {
            fleet.status(job)["attempt"] != attempt.as_str()
        });
        fleet.json(&["cancel", &job.to_string()]);
        finish(&fleet, "a", &attempt, &json!("not-started"), &cleanup);
        if cleanup == failed() {
            assert_only_an_operator_frees_a(&fleet, &attempt);
        } else {
            assert_a_is_free(&fleet, &attempt);
        }
    }
}

/// A report without the running attempt ends its reservation, and then the worker
/// reports the failed cleanup.
#[test]
fn a_failed_cleanup_after_a_report_without_the_attempt_holds_the_machine() {
    for cleanup in [failed(), json!("clean")] {
        let fleet = start(PATIENT);
        let (_, attempt) = assigned_to_a(&fleet);
        begin(&fleet, "a", &attempt);
        observe(&fleet, "a", &[]);
        assert_eq!(fleet.capacity("a")["reservations"], json!([]));
        finish(&fleet, "a", &attempt, &json!({ "code": 0 }), &cleanup);
        if cleanup == failed() {
            assert_only_an_operator_frees_a(&fleet, &attempt);
        } else {
            assert_a_is_free(&fleet, &attempt);
        }
    }
}

/// The operator edits the configuration and restarts the service. The quarantine is
/// the same afterwards, on the same machine, also when the edit is undone.
#[test]
fn a_quarantine_stays_on_its_machine_when_the_configuration_changes() {
    let mut fleet = start(PATIENT);
    let (_, attempt) = assigned_to_a(&fleet);
    begin(&fleet, "a", &attempt);
    finish(&fleet, "a", &attempt, &json!({ "code": 0 }), &failed());
    let opened = fleet.capacity("a")["quarantines"].clone();
    assert_eq!(opened[0]["machine"], "a");
    assert_eq!(opened[0]["reason"], REASON);

    let service = std::fs::read_to_string(fleet.path("service.toml")).unwrap();
    let classes = std::fs::read_to_string(fleet.path("classes.toml")).unwrap();
    let manual = service.replace("id = \"a\"", "id = \"a\"\nplacement = \"manual\"");
    let slow = service.replace("speed = 2", "speed = 0.1");
    let edits = [
        ("machine a is removed", without("a", &service), classes.clone()),
        ("machine a is manual", manual, classes.clone()),
        ("machine a is slower than b", slow, classes.clone()),
        (
            "the class is gone",
            service.clone(),
            classes.replace("[work]", "[other]"),
        ),
        (
            "the class needs less",
            service.clone(),
            classes.replace("cpu = 400", "cpu = 1"),
        ),
    ];
    for (edit, edited_service, edited_classes) in edits {
        for (service, classes) in [(&edited_service, &edited_classes), (&service, &classes)] {
            fleet.stop_service();
            std::fs::write(fleet.path("service.toml"), service).unwrap();
            std::fs::write(fleet.path("classes.toml"), classes).unwrap();
            fleet.start_service();
            assert_eq!(fleet.capacity("a")["quarantines"], opened, "{edit}");
            fleet.assert_held("a", &attempt);
            assert_eq!(fleet.quarantined("b"), [""; 0], "{edit}");
        }
    }

    // An operator can clear it while the machine is out of the configuration, and it stays closed.
    fleet.stop_service();
    std::fs::write(fleet.path("service.toml"), without("a", &service)).unwrap();
    fleet.start_service();
    let (status, answer) = fleet.clear("a", &attempt);
    assert_eq!(status, 200, "{answer}");
    fleet.stop_service();
    std::fs::write(fleet.path("service.toml"), service).unwrap();
    fleet.start_service();
    assert_eq!(fleet.quarantined("a"), [""; 0]);
}

/// The service configuration without one machine and its worker's credential.
fn without(machine: &str, service: &str) -> String {
    let names = [format!("id = \"{machine}\""), format!("machine = \"{machine}\"")];
    let parts = service.split("\n[[").enumerate().filter_map(|(index, part)| {
        let about = names.iter().any(|name| part.contains(name));
        (!about).then(|| {
            if index == 0 {
                part.to_owned()
            } else {
                format!("\n[[{part}")
            }
        })
    });
    parts.collect()
}

fn event_log(fleet: &Fleet) -> rusqlite::Connection {
    rusqlite::Connection::open(fleet.path("service-data").join("events.sqlite3")).unwrap()
}

/// How often the event log stores a configuration.
fn configurations_logged(fleet: &Fleet) -> u64 {
    let count = "SELECT count(*) FROM events WHERE event LIKE '{\"configuration\"%'";
    event_log(fleet).query_row(count, [], |row| row.get(0)).unwrap()
}

/// The part of a configuration that makes the service a thread broker.
const THREADS: &str = "
[threads]
cores_per_thread = 1
mb_per_thread = 1000
[threads.hosts.rack]
limit = 1
[threads.hosts.rack.environments.east]
limit = 1
protect_cores = 0
protect_mb = 0
projects = [\"example/repo\"]
";

/// A thread broker never hears a workload event, and an older binary cannot read a log with a
/// configuration in it. So a service stores one before its first workload event, and then only when
/// it changed.
#[test]
fn a_service_logs_its_configuration_before_the_first_workload_event() {
    let mut fleet = configure(PATIENT);
    let service = std::fs::read_to_string(fleet.path("service.toml")).unwrap();
    let broker = without("a", &without("b", &service)) + THREADS;
    let service = service + THREADS;
    let restart = |fleet: &mut Fleet, config: &str| {
        std::fs::write(fleet.path("service.toml"), config).unwrap();
        fleet.start_service();
        let hold =
            json!({ "op": "reserve", "key": "k", "project": "example/repo", "model": "codex/example", "samples": {} });
        let (status, answer) = fleet.post("/threads", "test-token", &hold);
        assert_eq!(status, 200, "{answer}");
        fleet.stop_service();
        configurations_logged(fleet)
    };
    for config in [&broker, &service, &broker] {
        assert_eq!(restart(&mut fleet, config), 0);
    }
    fleet.start_service();
    submit(&fleet);
    submit(&fleet);
    fleet.stop_service();
    assert_eq!(configurations_logged(&fleet), 1);
    let first = "SELECT event FROM events WHERE event != '\"restarted\"' ORDER BY seq LIMIT 1";
    let first: String = event_log(&fleet).query_row(first, [], |row| row.get(0)).unwrap();
    assert!(first.starts_with("{\"configuration\""), "{first}");
    for (config, logged) in [(&broker, 1), (&service, 2), (&service, 2), (&broker, 3)] {
        assert_eq!(restart(&mut fleet, config), logged);
    }
}

/// The job is submitted while the service has no machines, and runs once it has some. Its class is
/// gone later. The job and its quarantine stay as they were, because the log says which class the
/// job was accepted under.
#[test]
fn a_job_submitted_before_the_first_machine_keeps_its_class() {
    let mut fleet = configure(PATIENT);
    let service = std::fs::read_to_string(fleet.path("service.toml")).unwrap();
    let classes = std::fs::read_to_string(fleet.path("classes.toml")).unwrap();
    std::fs::write(fleet.path("service.toml"), without("a", &without("b", &service))).unwrap();
    fleet.start_service();
    let job = submit(&fleet);
    assert_eq!(state(&fleet.status(job)), "queued");
    fleet.stop_service();
    std::fs::write(fleet.path("service.toml"), service).unwrap();
    fleet.start_service();
    observe(&fleet, "a", &[]);
    let attempt = format!("{job}.1");
    wait_until("the job to be assigned", Duration::from_secs(60), || {
        fleet.status(job)["attempt"] == attempt.as_str()
    });
    begin(&fleet, "a", &attempt);
    finish(&fleet, "a", &attempt, &json!({ "code": 0 }), &failed());
    fleet.assert_held("a", &attempt);

    for classes in [&classes.replace("[work]", "[other]"), &classes] {
        fleet.stop_service();
        std::fs::write(fleet.path("classes.toml"), classes).unwrap();
        fleet.start_service();
        fleet.assert_held("a", &attempt);
        assert_eq!(state(&fleet.status(job)), "succeeded");
    }
}

/// Starts the service on a log that it must refuse, and returns what it said.
fn refused(fleet: &mut Fleet) -> String {
    let rows = |fleet: &Fleet| -> Vec<(i64, String)> {
        let log = event_log(fleet);
        let mut all = log.prepare("SELECT seq, event FROM events ORDER BY seq").unwrap();
        let rows = all.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    };
    let before = rows(fleet);
    let said = fleet.path("refused.log");
    let service = Command::new(super::super::FLEET)
        .args(["serve", "--config"])
        .arg(fleet.path("service.toml"))
        .stderr(std::fs::File::create(&said).unwrap())
        .spawn();
    fleet.service = Some(service.unwrap());
    wait_until("the service to give up", Duration::from_secs(60), || {
        fleet.service.as_mut().unwrap().try_wait().unwrap().is_some()
    });
    assert_eq!(rows(fleet), before, "a refusal leaves the log as it was");
    std::fs::read_to_string(said).unwrap()
}

/// A log from an earlier build cannot be replayed under today's rules. One build stored no
/// configuration. A later one stored it under another name, with another meaning.
#[test]
fn a_workload_log_of_an_earlier_build_is_refused() {
    let mut fleet = start(PATIENT);
    submit(&fleet);
    fleet.stop_service();
    let rename = |fleet: &Fleet, from: &str, to: &str| {
        let sql = "UPDATE events SET event = replace(event, ?1, ?2) WHERE event LIKE ?1 || '%'";
        assert_eq!(event_log(fleet).execute(sql, [from, to]).unwrap(), 1);
    };
    rename(&fleet, "{\"configuration\"", "{\"configured\"");
    let said = refused(&mut fleet);
    assert!(said.contains("Another version of fleet wrote"), "{said}");
    rename(&fleet, "{\"configured\"", "{\"configuration\"");
    fleet.start_service();
    fleet.stop_service();

    let removed = event_log(&fleet).execute("DELETE FROM events WHERE event LIKE '{\"configuration\"%'", []);
    assert_eq!(removed.unwrap(), 1);
    let said = refused(&mut fleet);
    assert!(said.contains("an earlier version of fleet"), "{said}");

    event_log(&fleet)
        .execute("DELETE FROM events WHERE event LIKE '{\"submit\"%'", [])
        .unwrap();
    fleet.start_service();
}

/// The configuration changes while the attempt still runs. Its machine leaves placement, and the
/// failed cleanup is reported after the restart.
#[test]
fn a_failed_cleanup_reported_after_a_configuration_change_holds_its_machine() {
    let mut fleet = start(PATIENT);
    let (job, attempt) = assigned_to_a(&fleet);
    begin(&fleet, "a", &attempt);
    fleet.stop_service();
    let service = std::fs::read_to_string(fleet.path("service.toml")).unwrap();
    let manual = service.replace("id = \"a\"", "id = \"a\"\nplacement = \"manual\"");
    std::fs::write(fleet.path("service.toml"), manual).unwrap();
    fleet.start_service();
    assert_eq!(fleet.status(job)["machine"], "a");
    finish(&fleet, "a", &attempt, &json!({ "code": 0 }), &failed());
    assert_eq!(state(&fleet.status(job)), "succeeded");
    fleet.assert_held("a", &attempt);
    assert_eq!(fleet.quarantined("b"), [""; 0]);
}

/// The stored report that opens a quarantine names the machine itself.
#[test]
fn the_stored_report_of_a_failed_cleanup_names_its_machine() {
    let mut fleet = start(PATIENT);
    let (_, attempt) = assigned_to_a(&fleet);
    begin(&fleet, "a", &attempt);
    finish(&fleet, "a", &attempt, &json!({ "code": 0 }), &failed());
    fleet.stop_service();
    let log = rusqlite::Connection::open(fleet.path("service-data").join("events.sqlite3")).unwrap();
    let text: String = log
        .query_row("SELECT event FROM events WHERE event LIKE '%locked%'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let event: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(event["finished"]["attempt"], attempt.as_str(), "{event}");
    assert_eq!(event["finished"]["machine"], "a", "{event}");
}

/// The clear is committed before the audit line is written, so a full disk or a wrong
/// file there must not turn it into an error.
#[test]
fn a_committed_clear_succeeds_when_its_audit_line_cannot_be_written() {
    let mut fleet = start(PATIENT);
    let (_, attempt) = assigned_to_a(&fleet);
    begin(&fleet, "a", &attempt);
    finish(&fleet, "a", &attempt, &json!({ "code": 0 }), &failed());
    std::fs::create_dir(fleet.path("service-data").join("quarantines.jsonl")).unwrap();

    // A clear that names the wrong machine or attempt is still an error, and closes nothing.
    assert_eq!(fleet.clear("b", &attempt).0, 409);
    assert_eq!(fleet.clear("a", "1.2").0, 409);
    assert_eq!(fleet.clear("nowhere", &attempt).0, 404);
    fleet.assert_held("a", &attempt);

    let (status, answer) = fleet.clear("a", &attempt);
    assert_eq!(status, 200, "{answer}");
    fleet.stop_service();
    fleet.start_service();
    assert_eq!(fleet.quarantined("a"), [""; 0]);
}

/// Makes the log refuse every event that starts with `event`, as a full disk would.
fn refuse(fleet: &Fleet, event: &str) {
    let trigger = format!(
        "CREATE TRIGGER refuse BEFORE INSERT ON events WHEN NEW.event LIKE '{event}%'
         BEGIN SELECT RAISE(FAIL, 'the disk is full'); END"
    );
    event_log(fleet).execute_batch(&trigger).unwrap();
}

fn accept_again(fleet: &Fleet) {
    event_log(fleet).execute_batch("DROP TRIGGER refuse").unwrap();
}

/// The class `pinned` runs only on `a`.
fn submit_pinned(fleet: &Fleet) -> u64 {
    fleet.submit(&["--no-source", "--class", "pinned", "--", "true"])
}

/// The clear is committed, and the tick that places the next job on the machine is not. The answer
/// is about the clear, and the timer's tick places the job later. A clear that is not committed is
/// an error, and closes nothing.
#[test]
fn a_committed_clear_succeeds_when_the_tick_after_it_fails() {
    let fleet = start(PATIENT);
    let (_, attempt) = assigned_to_a(&fleet);
    begin(&fleet, "a", &attempt);
    finish(&fleet, "a", &attempt, &json!({ "code": 0 }), &failed());
    let waiting = submit_pinned(&fleet);
    assert_eq!(state(&fleet.status(waiting)), "queued");

    refuse(&fleet, "{\"clear-quarantine\"");
    assert_eq!(fleet.clear("a", &attempt).0, 500);
    fleet.assert_held("a", &attempt);
    accept_again(&fleet);

    refuse(&fleet, "\"tick\"");
    let (status, answer) = fleet.clear("a", &attempt);
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["quarantines"], json!([]), "{answer}");
    assert_eq!(state(&fleet.status(waiting)), "queued");
    accept_again(&fleet);
    wait_until("the timer's tick", Duration::from_secs(60), || {
        fleet.status(waiting)["machine"] == "a"
    });
}

/// The same tick follows a submit, a result, a cancel and a report that ends a reservation. Each
/// helper here asserts that the service took the event.
#[test]
fn every_committed_event_succeeds_when_the_tick_after_it_fails() {
    let fleet = start(PATIENT);
    let (first, one) = assigned_to_a(&fleet);
    let (second, two) = assigned_to_a(&fleet);
    begin(&fleet, "a", &one);
    begin(&fleet, "a", &two);
    refuse(&fleet, "\"tick\"");
    let third = submit(&fleet);
    assert_eq!(state(&fleet.status(third)), "queued");
    finish(&fleet, "a", &one, &json!({ "code": 0 }), &json!("clean"));
    assert_eq!(state(&fleet.status(first)), "succeeded");
    fleet.json(&["cancel", &second.to_string()]);
    assert_eq!(state(&fleet.status(second)), "cancelled");
    observe(&fleet, "a", &[]);
    assert_eq!(fleet.capacity("a")["reservations"], json!([]));
}

/// The same for a person's answer, which also has an audit line. The scheduler has taken the
/// answer, so asking again is refused.
#[test]
fn a_committed_resolve_succeeds_when_its_tick_and_its_audit_line_fail() {
    let hasty = PATIENT
        .replace("stale_after_ms = 60000", "stale_after_ms = 5000")
        .replace("lease_ms = 120000", "lease_ms = 6000");
    let fleet = start(&hasty);
    let job = submit_pinned(&fleet);
    let attempt = format!("{job}.1");
    begin(&fleet, "a", &attempt);
    wait_until("the lease to run out", Duration::from_secs(60), || {
        state(&fleet.status(job)) == "needs-confirmation"
    });
    submit_pinned(&fleet);
    refuse(&fleet, "\"tick\"");
    std::fs::create_dir(fleet.path("service-data").join("resolutions.jsonl")).unwrap();
    let resolve = || {
        fleet.post(
            &format!("/jobs/{job}/resolve"),
            "operator-token",
            &json!({ "ran": true }),
        )
    };
    let (status, answer) = resolve();
    assert_eq!(status, 200, "{answer}");
    assert_eq!(state(&answer), "ran-no-result", "{answer}");
    assert_eq!(resolve().0, 409);
}

/// The configurations that differ from `service` in one fact about machine `a`, and that would not
/// put a job of the class `work` there any more.
fn edits_that_forbid_a(service: &str) -> [(&'static str, String); 5] {
    let a = |old: &str, new: &str| service.replacen(old, new, 1);
    [
        ("it is disposable", a("trust = \"trusted\"", "trust = \"disposable\"")),
        ("it is manual", a("id = \"a\"", "id = \"a\"\nplacement = \"manual\"")),
        (
            "it takes no such class",
            a("id = \"a\"", "id = \"a\"\nclasses = [\"pinned\"]"),
        ),
        ("it is too small", a("cores = 1000", "cores = 300")),
        ("it is gone", without("a", service)),
    ]
}

/// The operator edits the configuration while a job is assigned to `a` and has not started. The
/// job moves to `b`, and the worker on `a` that asks to start it, late, may not.
#[test]
fn an_assignment_that_the_configuration_now_forbids_is_taken_back() {
    for index in 0..5 {
        let mut fleet = start(PATIENT);
        let (job, attempt) = assigned_to_a(&fleet);
        fleet.stop_service();
        let service = std::fs::read_to_string(fleet.path("service.toml")).unwrap();
        let (edit, edited) = &edits_that_forbid_a(&service)[index];
        std::fs::write(fleet.path("service.toml"), edited).unwrap();
        fleet.start_service();
        wait_until("the job to move", Duration::from_secs(60), || {
            fleet.status(job)["machine"] == "b"
        });
        if !fleet.capacity("a").is_null() {
            assert_eq!(fleet.capacity("a")["reservations"], json!([]), "{edit}");
            let (_, orders) = fleet.get_with_token("/workers/a/orders?wait_ms=0", "worker-a-token");
            assert_eq!(orders, json!({ "assign": [], "stop": [] }), "{edit}");
            let (status, answer) = fleet.post(&format!("/attempts/{attempt}/started"), "worker-a-token", &json!(null));
            assert_eq!(
                (status, &answer["refused"]["refusal"]),
                (200, &json!("not-current")),
                "{edit}: {answer}"
            );
        }
        begin(&fleet, "b", &format!("{job}.2"));
    }
}

/// An attempt that runs goes on under any of these edits, and its result counts. An assignment
/// that the scheduler would still make stays where it is.
#[test]
fn a_running_attempt_and_an_allowed_assignment_survive_a_configuration_change() {
    let mut fleet = start(PATIENT);
    let (job, attempt) = assigned_to_a(&fleet);
    begin(&fleet, "a", &attempt);
    let service = std::fs::read_to_string(fleet.path("service.toml")).unwrap();
    for (edit, edited) in &edits_that_forbid_a(&service)[..4] {
        fleet.stop_service();
        std::fs::write(fleet.path("service.toml"), edited).unwrap();
        fleet.start_service();
        assert_eq!(fleet.capacity("a")["reservations"], json!([attempt]), "{edit}");
        let beat = fleet.post(
            &format!("/attempts/{attempt}/heartbeat"),
            "worker-a-token",
            &json!(null),
        );
        assert!(beat.1["renewed"].is_object(), "{edit}: {beat:?}");
    }
    finish(&fleet, "a", &attempt, &json!({ "code": 0 }), &json!("clean"));
    assert_eq!(state(&fleet.status(job)), "succeeded");

    std::fs::write(fleet.path("service.toml"), &service).unwrap();
    fleet.stop_service();
    fleet.start_service();
    observe(&fleet, "a", &[]);
    let (_, waiting) = assigned_to_a(&fleet);
    fleet.stop_service();
    let slower = service.replacen("speed = 2", "speed = 1.5", 1);
    assert_ne!(slower, service);
    std::fs::write(fleet.path("service.toml"), slower).unwrap();
    fleet.start_service();
    begin(&fleet, "a", &waiting);
}
