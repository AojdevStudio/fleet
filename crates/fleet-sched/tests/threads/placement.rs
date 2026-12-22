use super::{Command, FLEET, Fleet, STEADY, Stdio, Value, Write, configure};

#[test]
fn racing_parents_reserve_once_and_only_confirmed_completion_frees_a_slot() {
    let mut fleet = configure(STEADY);
    std::fs::OpenOptions::new()
        .append(true)
        .open(fleet.path("service.toml"))
        .unwrap()
        .write_all(
            br#"
[threads]
cores_per_thread = 1
mb_per_thread = 1000
[threads.hosts.rack]
limit = 1
[threads.hosts.rack.environments.east]
limit = 4
protect_cores = 1
protect_mb = 1000
projects = ["example/repo"]
[threads.hosts.rack.environments.west]
limit = 4
protect_cores = 1
protect_mb = 1000
projects = ["example/repo"]
"#,
        )
        .unwrap();
    let server = fleet.server();
    let token = fleet.path("token");
    let invoke = |body: Value| {
        let mut client = Command::new(FLEET)
            .args(["thread", "--server", &server, "--token-file"])
            .arg(&token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(client.stdin.take().unwrap(), &body).unwrap();
        client.wait_with_output().unwrap()
    };
    let call = |body: Value| {
        let out = invoke(body);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let claim = |key: &str| {
        let sample = serde_json::json!({
            "at_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis(),
            "cpu_count": 8, "cpu_used_percent": 10, "available_mb": 8000, "healthy": true,
            "active": 0, "projects":{"example/repo":"remote"}, "models":["codex/example"]
        });
        call(serde_json::json!({"op":"reserve","key":key,"project":"example/repo",
            "model":"codex/example","samples":{"east":sample,"west":sample}}))
    };
    fleet.start_service();
    let (winner, waiting) = std::thread::scope(|scope| {
        let a = scope.spawn(|| claim("first"));
        let b = claim("second");
        let a = a.join().unwrap();
        let (a, b) = if a["state"] == "launch" { (a, b) } else { (b, a) };
        assert_eq!(a["target"]["projectId"], "remote");
        assert_eq!(b["state"], "waiting");
        (
            a["key"].as_str().unwrap().to_owned(),
            b["key"].as_str().unwrap().to_owned(),
        )
    });
    fleet.stop_service();
    fleet.start_service();
    assert_eq!(claim(&winner)["state"], "held");
    assert_eq!(claim(&waiting)["state"], "waiting");
    call(serde_json::json!({"op":"finish","key":winner,"child":"finished-child"}));
    assert_eq!(claim(&waiting)["state"], "launch");
    assert_eq!(claim(&winner)["state"], "finished");
    for child in ["finished-child", " finished-child "] {
        let out = invoke(serde_json::json!({"op":"finish","key":waiting,"child":child}));
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("child ID"));
    }
    let status = call(serde_json::json!({"op":"status","key":waiting}));
    assert_eq!(status["state"], "held");
    assert_eq!(status["evidence"]["decision"]["target"]["projectId"], "remote");

    // A trusted parent can relinquish a permit it never sent. The key stays spent.
    let withdraw = serde_json::json!({"op":"not_started","key":waiting,"environment":status["environment"]});
    assert!(
        !invoke(serde_json::json!({"op":"not_started","key":waiting,"environment":"elsewhere"}))
            .status
            .success()
    );
    assert!(
        !invoke(serde_json::json!({"op":"not_started","key":winner,"environment":"east"}))
            .status
            .success()
    );
    assert_eq!(call(withdraw.clone())["state"], "withdrawn");
    fleet.stop_service();
    fleet.start_service();
    assert_eq!(call(withdraw)["state"], "withdrawn");
    assert_eq!(claim(&waiting)["state"], "withdrawn");
    assert!(
        !invoke(serde_json::json!({"op":"finish","key":waiting,"child":"later"}))
            .status
            .success()
    );
    assert_eq!(claim("replacement")["state"], "launch");
}

#[test]
fn provider_caps_bound_concurrent_holds_across_idle_environments() {
    let mut fleet = configure(STEADY);
    std::fs::OpenOptions::new()
        .append(true)
        .open(fleet.path("service.toml"))
        .unwrap()
        .write_all(
            br#"
[threads]
cores_per_thread = 1
mb_per_thread = 1000
[threads.providers]
acme = 2
blocked = 0
[threads.hosts.rack]
limit = 6
[threads.hosts.rack.environments.east]
limit = 3
protect_cores = 0
protect_mb = 0
projects = ["example/repo"]
[threads.hosts.rack.environments.west]
limit = 3
protect_cores = 0
protect_mb = 0
projects = ["example/repo"]
"#,
        )
        .unwrap();
    let server = fleet.server();
    let token = fleet.path("token");
    let invoke = |body: Value| {
        let mut client = Command::new(FLEET)
            .args(["thread", "--server", &server, "--token-file"])
            .arg(&token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(client.stdin.take().unwrap(), &body).unwrap();
        client.wait_with_output().unwrap()
    };
    let call = |body: Value| {
        let out = invoke(body);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let claim = |key: &str, model: &str| {
        let sample = serde_json::json!({
            "at_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis(),
            "cpu_count": 8, "cpu_used_percent": 10, "available_mb": 8000, "healthy": true,
            "active": 0, "projects":{"example/repo":"remote"},
            "models":["acme/model-a", "other/model-b", "blocked/model-c"]
        });
        call(serde_json::json!({"op":"reserve","key":key,"project":"example/repo",
            "model":model,"samples":{"east":sample,"west":sample}}))
    };
    fleet.start_service();

    // Limit 0 blocks all grants for that provider.
    let zero = claim("blocked-1", "blocked/model-c");
    assert_eq!(zero["state"], "waiting", "{zero}");
    assert_eq!(zero["verdicts"]["east"], "provider_limit", "{zero}");
    assert_eq!(zero["verdicts"]["west"], "provider_limit", "{zero}");

    // Two environments each have 3 free slots, but acme is capped at 2 fleet-wide.
    let a1 = claim("acme-1", "acme/model-a");
    assert_eq!(a1["state"], "launch", "{a1}");
    let a2 = claim("acme-2", "acme/model-a");
    assert_eq!(a2["state"], "launch", "{a2}");
    let a3 = claim("acme-3", "acme/model-a");
    assert_eq!(a3["state"], "waiting", "{a3}");
    assert_eq!(a3["verdicts"]["east"], "provider_limit", "{a3}");
    assert_eq!(a3["verdicts"]["west"], "provider_limit", "{a3}");

    // Unconfigured providers stay uncapped and still launch on idle machines.
    let other = claim("other-1", "other/model-b");
    assert_eq!(other["state"], "launch", "{other}");

    // Completing a hold frees one provider slot, so acme-3 now launches.
    call(serde_json::json!({"op":"finish","key":"acme-1","child":"child-a1"}));
    let a3_retry = claim("acme-3", "acme/model-a");
    assert_eq!(a3_retry["state"], "launch", "{a3_retry}");

    // At cap again; withdrawing acme-2 frees a provider slot so acme-4 launches.
    let a4 = claim("acme-4", "acme/model-a");
    assert_eq!(a4["state"], "waiting", "{a4}");
    let a2_env = a2["target"]["environmentId"].as_str().unwrap();
    call(serde_json::json!({"op":"not_started","key":"acme-2","environment":a2_env}));
    let a4_retry = claim("acme-4", "acme/model-a");
    assert_eq!(a4_retry["state"], "launch", "{a4_retry}");

    // Two racing reserves competing for the one remaining provider slot serialize atomically:
    // exactly one launches and the other waits with `provider_limit`.
    call(serde_json::json!({"op":"finish","key":"acme-4","child":"child-a4"}));
    std::thread::scope(|scope| {
        let r1 = scope.spawn(|| claim("race-1", "acme/model-a"));
        let r2 = claim("race-2", "acme/model-a");
        let r1 = r1.join().unwrap();
        let (won, lost) = if r1["state"] == "launch" { (r1, r2) } else { (r2, r1) };
        assert_eq!(won["state"], "launch", "{won}");
        assert_eq!(lost["state"], "waiting", "{lost}");
        assert_eq!(lost["verdicts"]["east"], "provider_limit", "{lost}");
        assert_eq!(lost["verdicts"]["west"], "provider_limit", "{lost}");
    });
}

#[test]
fn hold_expires_over_http_and_refuses_stale_or_expired_reports() {
    let mut fleet = configure(STEADY);
    std::fs::OpenOptions::new()
        .append(true)
        .open(fleet.path("service.toml"))
        .unwrap()
        .write_all(
            br#"
[threads]
cores_per_thread = 1
mb_per_thread = 1000
hold_ttl_ms = 250
[threads.hosts.rack]
limit = 1
[threads.hosts.rack.environments.east]
limit = 1
protect_cores = 0
protect_mb = 0
projects = ["example/repo"]
"#,
        )
        .unwrap();
    let server = fleet.server();
    let token = fleet.path("token");
    let invoke = |body: Value| {
        let mut client = Command::new(FLEET)
            .args(["thread", "--server", &server, "--token-file"])
            .arg(&token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(client.stdin.take().unwrap(), &body).unwrap();
        client.wait_with_output().unwrap()
    };
    let call = |body: Value| {
        let out = invoke(body);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let claim = |key: &str| {
        let sample = serde_json::json!({
            "at_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis(),
            "cpu_count": 8, "cpu_used_percent": 10, "available_mb": 8000, "healthy": true,
            "active": 0, "projects":{"example/repo":"remote"}, "models":["codex/example"]
        });
        call(serde_json::json!({"op":"reserve","key":key,"project":"example/repo",
            "model":"codex/example","samples":{"east":sample}}))
    };
    fleet.start_service();

    // First grant carries fence 1; a report with a stale fence is refused.
    let first = claim("hold-1");
    assert_eq!(first["state"], "launch", "{first}");
    assert_eq!(first["fence"], 1, "{first}");
    let stale = invoke(serde_json::json!({"op":"finish","key":"hold-1","child":"c1","fence":0}));
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale fence"));

    // Wait past hold_ttl_ms so hold-1 expires and frees capacity.
    std::thread::sleep(std::time::Duration::from_millis(350));

    // Late reports on the expired hold are refused without mutating the store.
    let late_finish = invoke(serde_json::json!({"op":"finish","key":"hold-1","child":"c1","fence":1}));
    assert!(!late_finish.status.success());
    assert!(String::from_utf8_lossy(&late_finish.stderr).contains("expired"));
    let late_withdraw = invoke(serde_json::json!({"op":"not_started","key":"hold-1","environment":"east","fence":1}));
    assert!(!late_withdraw.status.success());
    assert!(String::from_utf8_lossy(&late_withdraw.stderr).contains("expired"));

    // Reclaimed capacity durably expires hold-1 and grants hold-2 with fence 2; matching fence finishes cleanly.
    let second = claim("hold-2");
    assert_eq!(second["state"], "launch", "{second}");
    assert_eq!(second["fence"], 2, "{second}");
    // Legacy status (no allow_expired) reports withdrawn; opt-in status reports expired.
    assert_eq!(
        call(serde_json::json!({"op":"status","key":"hold-1"}))["state"],
        "withdrawn"
    );
    assert_eq!(
        call(serde_json::json!({"op":"status","key":"hold-1","allow_expired":true}))["state"],
        "expired"
    );
    let done = call(serde_json::json!({"op":"finish","key":"hold-2","child":"c2","fence":2}));
    assert_eq!(done["state"], "finished", "{done}");
}

/// A current store with a broker clock, in a service folder with thread routing on.
fn thread_store(fleet: &Fleet) -> rusqlite::Connection {
    std::fs::OpenOptions::new()
        .append(true)
        .open(fleet.path("service.toml"))
        .unwrap()
        .write_all(
            br#"
[threads]
cores_per_thread = 1
mb_per_thread = 1000
[threads.hosts.rack]
limit = 1
[threads.hosts.rack.environments.east]
limit = 1
protect_cores = 0
protect_mb = 0
projects = ["example/repo"]
"#,
        )
        .unwrap();
    std::fs::create_dir_all(fleet.path("service-data")).unwrap();
    let db = rusqlite::Connection::open(fleet.path("service-data/threads.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TABLE requests (
             key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
             environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL,
             granted_ms INTEGER, expires_at_ms INTEGER, fence INTEGER, expired_ms INTEGER
         );
         CREATE TABLE withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));
         CREATE TABLE broker_clock (id INTEGER PRIMARY KEY CHECK (id = 1), high_water_ms INTEGER NOT NULL);",
    )
    .unwrap();
    db
}

fn thread_store_command(fleet: &Fleet, args: &[&str]) -> Command {
    let mut command = Command::new(FLEET);
    command
        .args(["thread-store", "--config"])
        .arg(fleet.path("service.toml"))
        .args(args);
    command
}

/// An operator command once gave a hold past its deadline a new one and kept its old fence.
#[test]
fn cli_thread_store_has_no_command_that_revives_an_expired_hold() {
    let fleet = configure(STEADY);
    thread_store(&fleet)
        .execute_batch(
            "INSERT INTO requests VALUES
                 ('a', 'example/repo', 'codex/example', 'east', NULL, '{}', 10000, 10200, 1, NULL);",
        )
        .unwrap();
    let store = fleet.path("service-data/threads.sqlite3");
    let before = std::fs::read(&store).unwrap();

    let output = thread_store_command(&fleet, &["reconcile", "--apply", "--keep-live", "a"])
        .output()
        .unwrap();

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unrecognized subcommand 'reconcile'"), "{stderr}");
    assert_eq!(std::fs::read(&store).unwrap(), before);
}

/// `reset-clock --apply` can wait for SQLite's write lock. The time it stores is read after that.
#[test]
fn cli_reset_clock_stores_a_time_read_after_it_holds_the_write_lock() {
    let unix_ms = || {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        i64::try_from(since.as_millis()).unwrap()
    };
    let fleet = configure(STEADY);
    let db = thread_store(&fleet);
    let ahead = unix_ms() + 3_600_000;
    db.execute("INSERT INTO broker_clock VALUES (1, ?1)", [ahead]).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();

    let child = thread_store_command(&fleet, &["reset-clock", "--apply"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The command creates serve.lock before it opens the store.
    let lock = fleet.path("service-data/serve.lock");
    for _ in 0..6000 {
        if lock.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(lock.exists(), "reset-clock did not start");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let released = unix_ms();
    db.execute_batch("COMMIT").unwrap();
    let output = child.wait_with_output().unwrap();

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let mark: i64 = db
        .query_row("SELECT high_water_ms FROM broker_clock WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert!(
        mark >= released,
        "stored {mark}, read {} ms before the lock was free",
        released - mark
    );
    assert!(mark < ahead, "the mark was not reset");
}

#[test]
fn cli_thread_store_prepare_downgrade_dry_run_and_apply() {
    let mut fleet = configure(STEADY);
    std::fs::OpenOptions::new()
        .append(true)
        .open(fleet.path("service.toml"))
        .unwrap()
        .write_all(
            br#"
[threads]
cores_per_thread = 1
mb_per_thread = 1000
hold_ttl_ms = 200
[threads.hosts.rack]
limit = 1
[threads.hosts.rack.environments.east]
limit = 1
protect_cores = 0
protect_mb = 0
projects = ["example/repo"]
"#,
        )
        .unwrap();
    std::fs::create_dir_all(fleet.path("service-data")).unwrap();
    let store = fleet.path("service-data/threads.sqlite3");
    {
        let db = rusqlite::Connection::open(&store).unwrap();
        db.execute_batch(
            r#"
            CREATE TABLE requests (
                key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
                environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL,
                granted_ms INTEGER, expires_at_ms INTEGER, fence INTEGER, expired_ms INTEGER
            );
            CREATE TABLE withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));
            CREATE TABLE broker_clock (id INTEGER PRIMARY KEY CHECK (id = 1), high_water_ms INTEGER NOT NULL);
            INSERT INTO broker_clock VALUES (1, 10500);
            INSERT INTO requests VALUES
                ('first', 'example/repo', 'codex/example', 'east', NULL,
                 '{"now": 10000, "decision": {"target": null, "verdicts": {"east": {"free": 1}}}}',
                 10000, 10200, 1, 10500);
            "#,
        )
        .unwrap();
    }
    let before = std::fs::read(&store).unwrap();

    // Refuses while broker is running.
    fleet.start_service();
    let locked = Command::new(FLEET)
        .args(["thread-store", "--config"])
        .arg(fleet.path("service.toml"))
        .args(["prepare-downgrade", "--json"])
        .output()
        .unwrap();
    assert!(!locked.status.success());
    fleet.stop_service();

    // Dry run lists `first` and leaves bytes untouched.
    let dry = Command::new(FLEET)
        .args(["thread-store", "--config"])
        .arg(fleet.path("service.toml"))
        .args(["prepare-downgrade", "--json"])
        .output()
        .unwrap();
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["applied"], false);
    assert_eq!(dry_json["stamped_expired_keys"], serde_json::json!(["first"]));
    assert_eq!(std::fs::read(&store).unwrap(), before);

    // Apply moves `first` into `withdrawn`.
    let applied = Command::new(FLEET)
        .args(["thread-store", "--config"])
        .arg(fleet.path("service.toml"))
        .args(["prepare-downgrade", "--apply", "--json"])
        .output()
        .unwrap();
    assert!(applied.status.success(), "{}", String::from_utf8_lossy(&applied.stderr));
    let applied_json: Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(applied_json["applied"], true);
    assert_eq!(applied_json["withdrawn_keys"], serde_json::json!(["first"]));
}

#[test]
fn cli_thread_store_reset_clock_dry_run_and_apply() {
    let mut fleet = configure(STEADY);
    std::fs::OpenOptions::new()
        .append(true)
        .open(fleet.path("service.toml"))
        .unwrap()
        .write_all(
            br#"
[threads]
cores_per_thread = 1
mb_per_thread = 1000
hold_ttl_ms = 200
max_clock_skew_ms = 5000
[threads.hosts.rack]
limit = 1
[threads.hosts.rack.environments.east]
limit = 1
protect_cores = 0
protect_mb = 0
projects = ["example/repo"]
"#,
        )
        .unwrap();
    std::fs::create_dir_all(fleet.path("service-data")).unwrap();
    let store = fleet.path("service-data/threads.sqlite3");
    let far_future = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
        + 86_400_000;
    {
        let db = rusqlite::Connection::open(&store).unwrap();
        db.execute_batch(&format!(
            r#"
            CREATE TABLE requests (
                key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
                environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL,
                granted_ms INTEGER, expires_at_ms INTEGER, fence INTEGER, expired_ms INTEGER
            );
            CREATE TABLE withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));
            CREATE TABLE broker_clock (id INTEGER PRIMARY KEY CHECK (id = 1), high_water_ms INTEGER NOT NULL);
            INSERT INTO broker_clock VALUES (1, {far_future});
            INSERT INTO requests VALUES
                ('stamped', 'example/repo', 'codex/example', 'east', NULL,
                 '{{"now": 10000, "decision": {{"target": null, "verdicts": {{"east": {{"free": 1}}}}}}}}',
                 10000, 10200, 1, {far_future});
            "#
        ))
        .unwrap();
    }
    let before = std::fs::read(&store).unwrap();

    // Refuses while broker is running.
    fleet.start_service();
    let locked = Command::new(FLEET)
        .args(["thread-store", "--config"])
        .arg(fleet.path("service.toml"))
        .args(["reset-clock", "--json"])
        .output()
        .unwrap();
    assert!(!locked.status.success());
    fleet.stop_service();

    // Dry run reports skew and does not write.
    let dry = Command::new(FLEET)
        .args(["thread-store", "--config"])
        .arg(fleet.path("service.toml"))
        .args(["reset-clock", "--json"])
        .output()
        .unwrap();
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["applied"], false);
    assert_eq!(dry_json["previous_high_water_ms"], far_future);
    assert!(dry_json["clock_skew_ms"].as_u64().unwrap() > 5_000);
    assert_eq!(std::fs::read(&store).unwrap(), before);

    // Apply resets `high_water_ms` back to wall time while keeping `stamped` expired.
    let applied = Command::new(FLEET)
        .args(["thread-store", "--config"])
        .arg(fleet.path("service.toml"))
        .args(["reset-clock", "--apply", "--json"])
        .output()
        .unwrap();
    assert!(applied.status.success(), "{}", String::from_utf8_lossy(&applied.stderr));
    let applied_json: Value = serde_json::from_slice(&applied.stdout).unwrap();
    assert_eq!(applied_json["applied"], true);
    assert!(applied_json["new_high_water_ms"].as_u64().unwrap() < far_future);
}
