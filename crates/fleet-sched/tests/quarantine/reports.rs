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

/// How often the event log stores a configuration.
fn configurations_logged(fleet: &Fleet) -> u64 {
    let log = rusqlite::Connection::open(fleet.path("service-data").join("events.sqlite3")).unwrap();
    let count = "SELECT count(*) FROM events WHERE event LIKE '{\"configured\"%'";
    log.query_row(count, [], |row| row.get(0)).unwrap()
}

/// A thread broker has no machines, and an older binary cannot read a log with a configuration in
/// it. So a service stores one from its first machine on, and then only when it changed.
#[test]
fn a_service_without_machines_logs_no_configuration() {
    let mut fleet = configure(PATIENT);
    let service = std::fs::read_to_string(fleet.path("service.toml")).unwrap();
    let broker = without("a", &without("b", &service));
    for (config, logged) in [(&broker, 0), (&broker, 0), (&service, 1), (&service, 1), (&broker, 2)] {
        std::fs::write(fleet.path("service.toml"), config).unwrap();
        fleet.start_service();
        fleet.stop_service();
        assert_eq!(configurations_logged(&fleet), logged);
    }
}

/// The same for an attempt that still runs. The machine leaves placement while it does, and the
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
