//! The board's read against a real SQLite store in a temporary folder.
use std::cell::Cell;

use rusqlite::ErrorCode;

use super::*;

/// The current schema with one held request.
const STORE: &str = r#"
CREATE TABLE requests (
    key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
    environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL,
    granted_ms INTEGER, expires_at_ms INTEGER, fence INTEGER, expired_ms INTEGER
);
CREATE TABLE withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));
INSERT INTO requests VALUES ('held', 'example/repo', 'codex/example', 'east', NULL,
    '{"now": 1000, "decision": {"target": null, "verdicts": {"east": {"free": 1}}}}',
    1000, 1801000, 1, NULL);
"#;

/// Whether a second connection can take the store's write lock at once.
fn writable_now(path: &Path) -> bool {
    let writer = Connection::open(path).unwrap();
    writer.busy_timeout(std::time::Duration::ZERO).unwrap();
    match writer.execute_batch("BEGIN EXCLUSIVE; ROLLBACK;") {
        Ok(()) => true,
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::DatabaseBusy => false,
        Err(e) => panic!("{e}"),
    }
}

fn broker() -> Broker {
    Broker {
        policy: toml::from_str(
            r#"
            cores_per_thread = 1
            mb_per_thread = 1000
            [hosts.rack]
            limit = 1
            [hosts.rack.environments.east]
            limit = 1
            protect_cores = 0
            protect_mb = 0
            projects = ["example/repo"]
            "#,
        )
        .unwrap(),
        stale_ms: 1000,
    }
}

/// When the board reads the clock, its snapshot is open: a second connection cannot take the
/// store's write lock at that moment. No sleep decides the order.
#[test]
fn the_clock_is_read_while_the_snapshot_is_open() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    Connection::open(&path).unwrap().execute_batch(STORE).unwrap();
    let locked_out = Cell::new(None);
    let clock = || {
        locked_out.set(Some(!writable_now(&path)));
        Ok(5000)
    };
    let board = broker().board(&path, Limit::default(), clock).unwrap();
    assert_eq!(
        locked_out.get(),
        Some(true),
        "the clock was read while a writer could still take the store"
    );
    assert_eq!(board.now_ms, 5000);
    assert_eq!(board.requests.len(), 1);
}

/// A first reserve can commit between the board's look for the store and its clock read. The
/// board then reads that store through its snapshot, so it never answers "nothing" with a clock
/// taken after the store had a record. The clock call itself commits the record, so no sleep
/// decides the order.
#[test]
fn a_store_created_while_the_first_run_reads_the_clock_is_read() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let created = Cell::new(false);
    let clock = || {
        if !created.replace(true) {
            Connection::open(&path).unwrap().execute_batch(STORE).unwrap();
        }
        Ok(5000)
    };
    let board = broker().board(&path, Limit::default(), clock).unwrap();
    assert!(created.get(), "the board never read the clock");
    assert_eq!(
        board.totals.requests, 1,
        "the board answered nothing after a grant: {board:?}"
    );
    assert_eq!(board.holds.get("held").map(String::as_str), Some("east"));
}

/// The read lock is gone when `snapshot` returns, before the board parses, counts or sorts
/// anything, whatever the store's size.
#[test]
fn the_read_lock_ends_when_the_snapshot_returns() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    Connection::open(&path).unwrap().execute_batch(STORE).unwrap();
    let snap = snapshot(&path, || Ok(5000)).unwrap();
    assert_eq!(snap.rows.len(), 1);
    assert!(
        writable_now(&path),
        "a writer is still locked out after the snapshot returned"
    );
}

/// A snapshot that fails leaves no lock either.
#[test]
fn a_failed_snapshot_leaves_no_lock() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE withdrawn (key TEXT PRIMARY KEY);")
        .unwrap();
    assert!(
        snapshot(&path, || Ok(5000)).is_err(),
        "a store with no requests table was read"
    );
    assert!(
        writable_now(&path),
        "a writer is still locked out after the snapshot failed"
    );
}

/// Reads a store holding the held request in [`STORE`] plus a request named `broken` with
/// `evidence`, one record per page.
fn read_with_evidence(evidence: &str) -> Result<Board, ApiError> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(STORE).unwrap();
    db.execute(
        "INSERT INTO requests (key, project, model, environment, child, evidence) VALUES ('broken', 'example/repo', 'codex/example', NULL, NULL, ?1)",
        [evidence],
    )
    .unwrap();
    broker().board(&path, Limit::try_from(1).unwrap(), || Ok(5000))
}

/// Malformed evidence fails the whole read, never drops the row or fills in a default. Each
/// broken row here is older than the held one, so it sits outside the one-record page.
#[test]
fn evidence_that_is_not_json_fails_the_read() {
    let read = read_with_evidence("not json at all");
    assert!(read.is_err(), "the board answered {read:?}");
}

#[test]
fn evidence_without_a_time_or_verdicts_fails_the_read() {
    for evidence in [
        r#"{"decision": {"target": null, "verdicts": {"east": "busy"}}}"#,
        r#"{"now": "500", "decision": {"target": null, "verdicts": {"east": "busy"}}}"#,
        r#"{"now": 500, "decision": {"target": null}}"#,
        r#"{"now": 500}"#,
    ] {
        let read = read_with_evidence(evidence);
        assert!(read.is_err(), "{evidence} answered {read:?}");
    }
}

#[test]
fn verdicts_of_the_wrong_shape_fail_the_read() {
    for evidence in [
        r#"{"now": 500, "decision": {"verdicts": {"east": "sideways"}}}"#,
        r#"{"now": 500, "decision": {"verdicts": ["east", "busy"]}}"#,
        r#"{"now": 500, "decision": {"verdicts": "busy"}}"#,
        r#"{"now": 500, "decision": {"verdicts": 7}}"#,
    ] {
        let read = read_with_evidence(evidence);
        assert!(read.is_err(), "{evidence} answered {read:?}");
    }
}

/// A time or verdict map of another JSON type fails the read. None is converted to a SQL value
/// that happens to fit: `false` is not time 0, and a string holding an object is not that object.
#[test]
fn a_time_or_verdicts_of_another_json_type_fail_the_read() {
    let cases = [
        r#"{"now": false, "decision": {"verdicts": {"east": "busy"}}}"#,
        r#"{"now": true, "decision": {"verdicts": {"east": "busy"}}}"#,
        r#"{"now": "500", "decision": {"verdicts": {"east": "busy"}}}"#,
        r#"{"now": 500, "decision": {"verdicts": "{\"east\": \"busy\"}"}}"#,
        r#"{"now": 500, "decision": {"verdicts": null}}"#,
    ];
    let accepted: Vec<&str> = cases.into_iter().filter(|e| read_with_evidence(e).is_ok()).collect();
    assert!(accepted.is_empty(), "the board read {accepted:?}");
}

/// The broker writes evidence with `serde_json`, which is strict JSON. SQLite also reads JSON5,
/// so evidence that is only JSON5 is not something the broker wrote, and it fails the read.
#[test]
fn evidence_that_is_only_json5_fails_the_read() {
    let cases = [
        r#"{now: 500, decision: {verdicts: {east: 'busy'}}}"#,
        r#"{"now": 500, "decision": {"verdicts": {"east": "busy"},},}"#,
        r#"{"now": 0x1F4, "decision": {"verdicts": {"east": "busy"}}}"#,
        r#"{"now": 500, /* note */ "decision": {"verdicts": {"east": "busy"}}}"#,
    ];
    let accepted: Vec<&str> = cases.into_iter().filter(|e| read_with_evidence(e).is_ok()).collect();
    assert!(accepted.is_empty(), "the board read {accepted:?}");
}

/// The bytes of text a snapshot hands back for its rows.
fn returned_bytes(rows: &[RawRow]) -> usize {
    rows.iter()
        .map(|(key, record, decided_ms, verdicts, intermediate_evidence)| {
            [
                Some(key),
                Some(&record.project),
                Some(&record.model),
                record.environment.as_ref(),
                record.child.as_ref(),
                record.ran_locally.as_ref(),
                decided_ms.as_ref(),
                verdicts.as_ref(),
                intermediate_evidence.as_ref(),
            ]
            .into_iter()
            .flatten()
            .map(String::len)
            .sum::<usize>()
        })
        .sum()
}

/// A read copies out of SQLite only what the board shows, so its memory does not grow with the
/// policy each decision's evidence repeats. 50 records whose evidence carries a 200 KiB policy
/// must come back in a few KiB.
#[test]
fn a_snapshot_copies_only_what_the_board_shows() {
    const RECORDS: usize = 50;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(STORE).unwrap();
    let projects: Vec<String> = (0..10_000).map(|i| format!("example/project-{i:05}")).collect();
    for i in 0..RECORDS {
        let evidence = serde_json::json!({
            "policy": {"hosts": {"rack": {"environments": {"east": {"projects": projects}}}}},
            "now": 2000 + i,
            "decision": {"target": null, "verdicts": {"east": "busy", "retired": {"free": 2}}}
        })
        .to_string();
        assert!(
            evidence.len() > 200 * 1024,
            "the fixture policy is only {} bytes",
            evidence.len()
        );
        db.execute(
            "INSERT INTO requests (key, project, model, environment, child, evidence) VALUES (?1, 'example/repo', 'codex/example', NULL, NULL, ?2)",
            rusqlite::params![format!("bulk-{i:02}"), evidence],
        )
        .unwrap();
    }
    let snap = snapshot(&path, || Ok(5000)).unwrap();
    assert_eq!(snap.rows.len(), RECORDS + 1);
    let bytes = returned_bytes(&snap.rows);
    assert!(
        bytes < 16 * 1024,
        "the snapshot returned {bytes} bytes for {} records",
        snap.rows.len()
    );
}

#[test]
fn a_hold_past_its_lifetime_no_longer_counts_on_the_board() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    Connection::open(&path).unwrap().execute_batch(STORE).unwrap();
    let after = 1000 + 2 * 60 * 60 * 1000;
    // Before any write transaction expires `held`, its capacity has not been reclaimed, so the
    // read-only board still shows it as held and writes nothing.
    let before_write = broker().board(&path, Limit::default(), || Ok(after)).unwrap();
    assert_eq!(before_write.holds, BTreeMap::from([("held".into(), "east".into())]));
    assert_eq!(before_write.totals.held, 1);
    assert_eq!(before_write.totals.expired, 0);

    // A write transaction past the deadline durably expires `held` and reclaims east for `next`.
    let next = serde_json::to_value(
        broker()
            .apply_at(&path, &reserve_req("next", after, false), after)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(next["state"], "launch");

    let board = broker().board(&path, Limit::default(), || Ok(after)).unwrap();
    assert_eq!(
        board.holds,
        BTreeMap::from([("next".into(), "east".into())]),
        "expired hold still counted against capacity: {:?}",
        board.holds
    );
    assert_eq!(board.totals.held, 1);
    assert_eq!(board.totals.expired, 1);
}

fn short_ttl_broker(hold_ttl_ms: u64, two_envs: bool) -> Broker {
    let west = if two_envs {
        r#"
            [hosts.rack.environments.west]
            limit = 1
            protect_cores = 0
            protect_mb = 0
            projects = ["example/repo"]
        "#
    } else {
        ""
    };
    let host_limit = if two_envs { 2 } else { 1 };
    Broker {
        policy: toml::from_str(&format!(
            r#"
            cores_per_thread = 1
            mb_per_thread = 1000
            hold_ttl_ms = {hold_ttl_ms}
            [hosts.rack]
            limit = {host_limit}
            [hosts.rack.environments.east]
            limit = 1
            protect_cores = 0
            protect_mb = 0
            projects = ["example/repo"]
            {west}
            "#
        ))
        .unwrap(),
        stale_ms: 1000,
    }
}

fn reserve_req(key: &str, now: u64, two_envs: bool) -> Request {
    let sample = crate::core::threads::Sample {
        at_ms: now,
        active: 0,
        cpu_count: 8,
        cpu_used_percent: 10,
        available_mb: 8000,
        healthy: true,
        projects: BTreeMap::from([("example/repo".into(), "remote".into())]),
        models: BTreeSet::from(["codex/example".into()]),
    };
    let mut samples = BTreeMap::from([("east".into(), sample.clone())]);
    if two_envs {
        samples.insert("west".into(), sample);
    }
    Request::Reserve {
        key: key.into(),
        project: "example/repo".into(),
        model: "codex/example".into(),
        samples,
        local: None,
        allow_expired: None,
    }
}

fn reserve_req_opt_in(key: &str, now: u64, two_envs: bool) -> Request {
    match reserve_req(key, now, two_envs) {
        Request::Reserve {
            key,
            project,
            model,
            samples,
            local,
            ..
        } => Request::Reserve {
            key,
            project,
            model,
            samples,
            local,
            allow_expired: Some(true),
        },
        _ => unreachable!(),
    }
}

/// F3.1: A granted hold records `granted_ms`, fixed `expires_at_ms`, and monotonic `fence`;
/// once a write transaction reclaims capacity past the deadline, `expired_ms` is durable and
/// stays expired across restarts, clock rollbacks, and lifetime changes.
#[test]
fn hold_records_grant_time_and_fence_and_expires_idempotently() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1000, false);

    // Grant k1 at t=10_000 -> fence 1, granted_ms 10_000, expires_at_ms 11_000.
    let g1 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k1", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g1["state"], "launch");
    assert_eq!(g1["fence"], 1);
    let db = Connection::open(&path).unwrap();
    let (granted, expires_at, fence, expired): (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = db
        .query_row(
            "SELECT granted_ms, expires_at_ms, fence, expired_ms FROM requests WHERE key='k1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        (granted, expires_at, fence, expired),
        (Some(10_000), Some(11_000), Some(1), None)
    );
    drop(db);

    // Before expiry (t=10_999), k1 still holds east so k2 waits.
    let w2 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k2", 10_999, false), 10_999)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(w2["state"], "waiting");

    // At expiry (t=11_000), before any write expires k1, the read-only board still shows k1 held.
    let board_before = broker.board(&path, Limit::default(), || Ok(11_000)).unwrap();
    assert_eq!(board_before.holds, BTreeMap::from([("k1".into(), "east".into())]));
    assert_eq!(board_before.totals.held, 1);
    assert_eq!(board_before.totals.expired, 0);

    // k2 now claims east with fence 2; in the same write transaction k1 becomes durably expired.
    let g2 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k2", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g2["state"], "launch");
    assert_eq!(g2["fence"], 2);
    let k1_again = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req_opt_in("k1", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(k1_again["state"], "expired");
    assert_eq!(k1_again["fence"], 1);
    let k1_legacy = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k1", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(k1_legacy["state"], "withdrawn");

    // Restart / re-read reproduces the exact same live holds and totals.
    let restarted = short_ttl_broker(1000, false);
    let board_after = restarted.board(&path, Limit::default(), || Ok(11_000)).unwrap();
    assert_eq!(board_after.holds, BTreeMap::from([("k2".into(), "east".into())]));
    assert_eq!(board_after.totals.held, 1);
    assert_eq!(board_after.totals.expired, 1);
    let board_repeat = restarted.board(&path, Limit::default(), || Ok(11_000)).unwrap();
    assert_eq!(board_after, board_repeat);
}

/// C3 & C6: Reports for an expired hold or with an old/mismatched fence are refused and leave the
/// store byte-for-byte unchanged. Matching fences and omitted fences (unpatched T3 clients) work.
#[test]
fn expired_and_stale_fence_reports_are_refused_without_modifying_store() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1000, false);

    // Explicit null fence is rejected at JSON parse time.
    assert!(
        serde_json::from_value::<Request>(json!({"op": "finish", "key": "k1", "child": "c1", "fence": null})).is_err()
    );
    assert!(
        serde_json::from_value::<Request>(
            json!({"op": "not_started", "key": "k1", "environment": "east", "fence": null})
        )
        .is_err()
    );

    // Grant k1 at t=10_000 (fence 1).
    let g1 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k1", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g1["fence"], 1);
    let snap_live = std::fs::read(&path).unwrap();

    // While live (t=10_500), stale/wrong fences on finish and not_started are refused and write nothing.
    for bad_fence in [Fence(0), Fence(2), Fence(99)] {
        let err = broker
            .apply_at(
                &path,
                &Request::Finish {
                    key: "k1".into(),
                    child: "c1".into(),
                    fence: Some(bad_fence),
                },
                10_500,
            )
            .unwrap_err();
        assert!(err.message.contains("stale fence"), "{}", err.message);
        let err = broker
            .apply_at(
                &path,
                &Request::NotStarted {
                    key: "k1".into(),
                    environment: "east".into(),
                    fence: Some(bad_fence),
                },
                10_500,
            )
            .unwrap_err();
        assert!(err.message.contains("stale fence"), "{}", err.message);
    }
    assert_eq!(std::fs::read(&path).unwrap(), snap_live);

    // After expiry (t=11_000), every finish/not_started (matching fence, stale fence, or no fence) is refused.
    for fence in [None, Some(Fence(0)), Some(Fence(1))] {
        let err = broker
            .apply_at(
                &path,
                &Request::Finish {
                    key: "k1".into(),
                    child: "c1".into(),
                    fence,
                },
                11_000,
            )
            .unwrap_err();
        assert!(err.message.contains("expired"), "{}", err.message);
        let err = broker
            .apply_at(
                &path,
                &Request::NotStarted {
                    key: "k1".into(),
                    environment: "east".into(),
                    fence,
                },
                11_000,
            )
            .unwrap_err();
        assert!(err.message.contains("expired"), "{}", err.message);
    }
    assert_eq!(std::fs::read(&path).unwrap(), snap_live);

    // Matching fence succeeds on finish (k2) and not_started (k3).
    let g2 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k2", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g2["fence"], 2);
    let f2 = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::Finish {
                    key: "k2".into(),
                    child: "child-2".into(),
                    fence: Some(Fence(2)),
                },
                11_100,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(f2["state"], "finished");

    let g3 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k3", 11_200, false), 11_200)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g3["fence"], 3);
    let w3 = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::NotStarted {
                    key: "k3".into(),
                    environment: "east".into(),
                    fence: Some(Fence(3)),
                },
                11_300,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(w3["state"], "withdrawn");

    // Unpatched T3 client omitting `fence` continues to succeed on live holds (C6).
    let g4 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k4", 11_400, false), 11_400)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g4["fence"], 4);
    let f4 = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::Finish {
                    key: "k4".into(),
                    child: "child-4".into(),
                    fence: None,
                },
                11_500,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(f4["state"], "finished");
}

/// C4: Legacy fixture databases (`threads-main.sqlite3` and `threads-board.sqlite3`) without
/// `granted_ms`/`fence` open cleanly, never expire pre-migration holds instantly, migrate on write
/// by stamping `granted_ms = migration_now` and monotonic fences, and expire normally thereafter.
#[test]
fn legacy_fixture_databases_open_and_migrate_safely() {
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let broker = short_ttl_broker(5_000, true);
    let migration_now = 1_800_000_000_000u64;

    for name in ["threads-main.sqlite3", "threads-board.sqlite3"] {
        let folder = tempfile::tempdir().unwrap();
        let copy = folder.path().join("threads.sqlite3");
        std::fs::copy(fixtures_dir.join(name), &copy).unwrap();

        // Read-only board before migration sees `old-held` as live (never expired instantly).
        let before = broker.board(&copy, Limit::default(), || Ok(migration_now)).unwrap();
        assert_eq!(
            before.holds,
            BTreeMap::from([("old-held".into(), "east".into())]),
            "{name}"
        );
        assert_eq!(before.totals.held, 1, "{name}");
        assert_eq!(before.totals.expired, 0, "{name}");

        // First write migrates `requests`, backfills `old-held` at migration_now with fence 1,
        // and grants `new-key` on west with fence 2.
        let reply = serde_json::to_value(
            broker
                .apply_at(&copy, &reserve_req("new-key", migration_now, true), migration_now)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(reply["state"], "launch", "{name} {reply}");
        assert_eq!(reply["target"]["environmentId"], "west", "{name} {reply}");
        assert_eq!(reply["fence"], 2, "{name} {reply}");

        let db = Connection::open(&copy).unwrap();
        let (old_granted, old_expires, old_fence): (Option<i64>, Option<i64>, Option<i64>) = db
            .query_row(
                "SELECT granted_ms, expires_at_ms, fence FROM requests WHERE key='old-held'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (old_granted, old_expires, old_fence),
            (
                Some(i64::try_from(migration_now).unwrap()),
                Some(i64::try_from(migration_now + 5_000).unwrap()),
                Some(1)
            ),
            "{name}"
        );
        let (new_granted, new_expires, new_fence): (Option<i64>, Option<i64>, Option<i64>) = db
            .query_row(
                "SELECT granted_ms, expires_at_ms, fence FROM requests WHERE key='new-key'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (new_granted, new_expires, new_fence),
            (
                Some(i64::try_from(migration_now).unwrap()),
                Some(i64::try_from(migration_now + 5_000).unwrap()),
                Some(2)
            ),
            "{name}"
        );
        drop(db);

        // Just before TTL ends, both holds are live.
        let mid = broker
            .board(&copy, Limit::default(), || Ok(migration_now + 4_999))
            .unwrap();
        assert_eq!(mid.totals.held, 2, "{name}");
        assert_eq!(mid.totals.expired, 0, "{name}");

        // Once TTL elapses after migration_now, a new reserve durably expires both holds and claims east with fence 3.
        let reclaimed = serde_json::to_value(
            broker
                .apply_at(
                    &copy,
                    &reserve_req("reclaimed", migration_now + 5_000, true),
                    migration_now + 5_000,
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(reclaimed["state"], "launch", "{name} {reclaimed}");
        assert_eq!(reclaimed["target"]["environmentId"], "east", "{name} {reclaimed}");
        assert_eq!(reclaimed["fence"], 3, "{name} {reclaimed}");

        let after = broker
            .board(&copy, Limit::default(), || Ok(migration_now + 5_000))
            .unwrap();
        assert_eq!(
            after.holds,
            BTreeMap::from([("reclaimed".into(), "east".into())]),
            "{name}"
        );
        assert_eq!(after.totals.held, 1, "{name}");
        assert_eq!(after.totals.expired, 2, "{name}");
    }
}

/// Finding 1a (F3.1 + F3.3): Grant A at 10_000 (ttl=1_000), reclaim and grant B at 11_000,
/// restart with wall clock stepped back to 10_999. A stays expired, only B holds east, and
/// late reports for A are refused without modifying the database bytes.
#[test]
fn finding1a_clock_rollback_after_reclaim_never_revives_hold() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    let ga = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ga["state"], "launch");
    assert_eq!(ga["fence"], 1);

    let gb = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("b", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(gb["state"], "launch");
    assert_eq!(gb["fence"], 2);

    // Restart broker with wall clock stepped back to 10_999.
    let restarted = short_ttl_broker(1_000, false);
    let board = restarted.board(&path, Limit::default(), || Ok(10_999)).unwrap();
    assert_eq!(board.holds, BTreeMap::from([("b".into(), "east".into())]));
    assert_eq!(board.totals.held, 1);
    assert_eq!(board.totals.expired, 1);
    assert_eq!(
        board.now_ms, 11_000,
        "board clock must not move backward past committed writes"
    );

    let snap = std::fs::read(&path).unwrap();
    for fence in [None, Some(Fence(1)), Some(Fence(0))] {
        let err = restarted
            .apply_at(
                &path,
                &Request::Finish {
                    key: "a".into(),
                    child: "child-a".into(),
                    fence,
                },
                10_999,
            )
            .unwrap_err();
        assert!(err.message.contains("expired"), "{}", err.message);
        let err = restarted
            .apply_at(
                &path,
                &Request::NotStarted {
                    key: "a".into(),
                    environment: "east".into(),
                    fence,
                },
                10_999,
            )
            .unwrap_err();
        assert!(err.message.contains("expired"), "{}", err.message);
    }
    assert_eq!(
        std::fs::read(&path).unwrap(),
        snap,
        "refused reports mutated the database"
    );

    // Positive control: B is live and finishes cleanly.
    let fb = serde_json::to_value(
        restarted
            .apply_at(
                &path,
                &Request::Finish {
                    key: "b".into(),
                    child: "child-b".into(),
                    fence: Some(Fence(2)),
                },
                10_999,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(fb["state"], "finished");
}

/// Finding 1b (F3.1 + F3.3): Grant A with 500 ms lifetime, expire and grant B, restart with
/// 60_000 ms lifetime. Neither the longer lifetime nor a clock rollback revives A, and a hold's
/// fixed deadline does not grow even before reclaim.
#[test]
fn finding1b_longer_ttl_after_restart_never_revives_hold() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let short = short_ttl_broker(500, false);

    let ga = serde_json::to_value(short.apply_at(&path, &reserve_req("a", 10_000, false), 10_000).unwrap()).unwrap();
    assert_eq!(ga["state"], "launch");
    assert_eq!(ga["fence"], 1);

    // Even before any write reclaims A, restarting with 60_000 ms TTL keeps A's fixed deadline 10_500.
    let long = short_ttl_broker(60_000, false);
    let snap_before_reclaim = std::fs::read(&path).unwrap();
    let err = long
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: None,
            },
            10_580,
        )
        .unwrap_err();
    assert!(err.message.contains("expired"), "{}", err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap_before_reclaim);

    // Reclaim with B at 10_580 under short TTL, then restart with 60_000 ms TTL.
    let gb = serde_json::to_value(short.apply_at(&path, &reserve_req("b", 10_580, false), 10_580).unwrap()).unwrap();
    assert_eq!(gb["state"], "launch");
    assert_eq!(gb["fence"], 2);

    let board = long.board(&path, Limit::default(), || Ok(10_600)).unwrap();
    assert_eq!(board.holds, BTreeMap::from([("b".into(), "east".into())]));
    assert_eq!(board.totals.held, 1);
    assert_eq!(board.totals.expired, 1);

    let snap = std::fs::read(&path).unwrap();
    let err = long
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            10_600,
        )
        .unwrap_err();
    assert!(err.message.contains("expired"), "{}", err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap);
}

/// F3.1 + F3.3: A large forward clock jump expires holds early (safe direction), pins the
/// high-water mark on write, and refuses late reports without modifying database bytes.
#[test]
fn forward_clock_jump_expires_early_and_reads_never_revive() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    broker
        .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
        .unwrap();

    // Read-only board before any write expires `a` shows it held (no capacity reclaimed, no revival on rollback).
    let read_late = broker.board(&path, Limit::default(), || Ok(500_000)).unwrap();
    assert_eq!(read_late.holds, BTreeMap::from([("a".into(), "east".into())]));
    let read_back = broker.board(&path, Limit::default(), || Ok(10_500)).unwrap();
    assert_eq!(read_back.holds, BTreeMap::from([("a".into(), "east".into())]));

    // Refused finish on forward jump writes nothing.
    let snap = std::fs::read(&path).unwrap();
    let err = broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            500_000,
        )
        .unwrap_err();
    assert!(err.message.contains("expired"), "{}", err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap);

    // Reserve B on forward jump expires A durably and advances high_water_ms to 500_000.
    let gb = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("b", 500_000, false), 500_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(gb["state"], "launch");
    assert_eq!(gb["fence"], 2);

    // Rolling back to 10_500 after the write still keeps A expired and refuses finish(A).
    let snap_after = std::fs::read(&path).unwrap();
    let err = broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            10_500,
        )
        .unwrap_err();
    assert!(err.message.contains("expired"), "{}", err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap_after);
    let board = broker.board(&path, Limit::default(), || Ok(10_500)).unwrap();
    assert_eq!(board.holds, BTreeMap::from([("b".into(), "east".into())]));
    assert_eq!(board.totals.expired, 1);
    assert_eq!(board.now_ms, 500_000);
}

/// F3.2: Inside `apply_with_clock`, the clock callback runs strictly after `BEGIN IMMEDIATE` holds
/// SQLite's write lock (no sleep required).
#[test]
fn clock_is_read_after_immediate_lock_is_acquired() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);
    broker
        .apply_at(&path, &reserve_req("seed", 10_000, false), 10_000)
        .unwrap();

    let locked_out = Cell::new(None);
    let _ = broker
        .apply_with_clock(&path, &reserve_req("k2", 10_500, false), || {
            locked_out.set(Some(!writable_now(&path)));
            Ok(10_500)
        })
        .unwrap();
    assert_eq!(
        locked_out.get(),
        Some(true),
        "apply_with_clock read the clock before taking the IMMEDIATE write lock"
    );
}

/// F3.2 + F3.3 (deterministic injected clock): A second SQLite connection holds `BEGIN IMMEDIATE`
/// while the clock advances past A's deadline. A waiting `finish(A)` is refused with DB bytes
/// unchanged, a waiting `reserve(B)` is granted with post-lock `granted_ms`/`expires_at_ms`,
/// and a waiting `reserve(C)` whose sample went stale while waiting is rejected as `Stale`.
#[test]
fn finding2_lock_contention_uses_post_lock_clock_for_finish_and_reserve() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(500, false);

    broker
        .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
        .unwrap();
    let snap_before_finish = std::fs::read(&path).unwrap();

    // 1. Waiting finish(a) must see the post-lock clock (10_600 >= 10_500) and be refused without mutation.
    let clock = Arc::new(AtomicU64::new(10_000));
    let mut holder = Connection::open(&path).unwrap();
    let tx = holder
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let path_a = path.clone();
    let clock_a = Arc::clone(&clock);
    let handle = std::thread::spawn(move || {
        let b = short_ttl_broker(500, false);
        entered_tx.send(()).unwrap();
        b.apply_with_clock(
            &path_a,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            || {
                assert!(!writable_now(&path_a), "clock read without write lock");
                Ok(clock_a.load(Ordering::SeqCst))
            },
        )
    });
    entered_rx.recv().unwrap();
    // Advance clock past A's deadline while holding the lock, then release the lock.
    std::thread::sleep(std::time::Duration::from_millis(40));
    clock.store(10_600, Ordering::SeqCst);
    tx.commit().unwrap();

    let err = handle.join().unwrap().unwrap_err();
    assert!(err.message.contains("expired"), "{}", err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap_before_finish);

    // 2. Waiting reserve(b) decided after lock gets granted_ms=10_600, expires_at_ms=11_100 (not born expired).
    let tx = holder
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let path_b = path.clone();
    let clock_b = Arc::clone(&clock);
    clock.store(10_000, Ordering::SeqCst);
    let handle = std::thread::spawn(move || {
        let b = short_ttl_broker(500, false);
        entered_tx.send(()).unwrap();
        // Sample taken at 10_600 is valid once clock advances to 10_600 under the lock.
        b.apply_with_clock(&path_b, &reserve_req("b", 10_600, false), || {
            assert!(!writable_now(&path_b), "clock read without write lock");
            Ok(clock_b.load(Ordering::SeqCst))
        })
    });
    entered_rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(40));
    clock.store(10_600, Ordering::SeqCst);
    tx.commit().unwrap();

    let gb = serde_json::to_value(handle.join().unwrap().unwrap()).unwrap();
    assert_eq!(gb["state"], "launch", "{gb}");
    assert_eq!(gb["fence"], 2, "{gb}");
    let (granted, expires_at): (i64, i64) = holder
        .query_row(
            "SELECT granted_ms, expires_at_ms FROM requests WHERE key='b'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((granted, expires_at), (10_600, 11_100));

    // 3. Waiting reserve(c) whose sample becomes stale while blocked on the lock must get Stale (waiting).
    let tx = holder
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let path_c = path.clone();
    let clock_c = Arc::clone(&clock);
    let handle = std::thread::spawn(move || {
        let b = short_ttl_broker(500, false);
        entered_tx.send(()).unwrap();
        // Sample at 10_600 with stale_ms=1000 is stale once clock reaches 12_000 under the lock.
        b.apply_with_clock(&path_c, &reserve_req("c", 10_600, false), || {
            Ok(clock_c.load(Ordering::SeqCst))
        })
    });
    entered_rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(40));
    clock.store(12_000, Ordering::SeqCst);
    tx.commit().unwrap();

    let gc = serde_json::to_value(handle.join().unwrap().unwrap()).unwrap();
    assert_eq!(gc["state"], "waiting", "{gc}");
    assert_eq!(gc["verdicts"]["east"], "stale", "{gc}");
}

/// Finding 2 (F3.2, real `Broker::apply` wall-clock path): Reproduces the reviewer's lock-contention
/// probe directly against `Broker::apply`. Fails on ebd5116 (where `now_ms()` is read before
/// `BEGIN IMMEDIATE`) and passes on HEAD.
#[test]
fn finding2_real_clock_lock_contention_refuses_late_finish_and_decides_reserve_after_lock() {
    use std::sync::mpsc;

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(150, false);

    let t0 = now_ms().unwrap();
    let ga = serde_json::to_value(broker.apply(&path, &reserve_req("a", t0, false)).unwrap()).unwrap();
    assert_eq!(ga["state"], "launch");
    let snap = std::fs::read(&path).unwrap();

    // Hold BEGIN IMMEDIATE past the 150 ms lifetime while `finish("a")` waits.
    let mut holder = Connection::open(&path).unwrap();
    let tx = holder
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let path_a = path.clone();
    let handle = std::thread::spawn(move || {
        let b = short_ttl_broker(150, false);
        entered_tx.send(()).unwrap();
        b.apply(
            &path_a,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: None,
            },
        )
    });
    entered_rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(260));
    tx.commit().unwrap();

    let err = handle.join().unwrap().unwrap_err();
    assert!(
        err.message.contains("expired"),
        "expected expired error, got: {}",
        err.message
    );
    assert_eq!(std::fs::read(&path).unwrap(), snap);

    // Hold BEGIN IMMEDIATE again while `reserve("b")` waits past 150 ms; grant must use post-lock time
    // and therefore NOT be already past its own deadline immediately upon return.
    let tx = holder
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let path_b = path.clone();
    let sample_t = now_ms().unwrap();
    let handle = std::thread::spawn(move || {
        let b = short_ttl_broker(150, false);
        entered_tx.send(()).unwrap();
        b.apply(&path_b, &reserve_req("b", sample_t, false))
    });
    entered_rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(260));
    tx.commit().unwrap();

    let gb = serde_json::to_value(handle.join().unwrap().unwrap()).unwrap();
    assert_eq!(gb["state"], "launch", "{gb}");
    let after_unlock = now_ms().unwrap();
    let (granted, expires_at): (i64, i64) = holder
        .query_row(
            "SELECT granted_ms, expires_at_ms FROM requests WHERE key='b'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        u64::try_from(expires_at).unwrap() > after_unlock,
        "b was granted with stale pre-lock time: granted={granted} expires_at={expires_at} after_unlock={after_unlock}"
    );
    let sb = serde_json::to_value(
        broker
            .apply(
                &path,
                &Request::Status {
                    key: "b".into(),
                    allow_expired: Some(true),
                },
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(sb["state"], "held", "{sb}");
}

/// Finding 3 (F3.4): Frozen-client contract test.
/// 1. Asserts both T3 patch files stay byte-identical to base by git blob ID.
/// 2. Compares the hand-written list of six legacy reply states against the `Reply` decoder in
///    `integrations/t3/automatic.patch`.
/// 3. Verifies every broker reply to a non-opted-in request stays in those six states (an expired
///    hold answers `withdrawn`, never `expired` or `launch`), and opt-in `allow_expired: true`
///    answers `expired`.
#[test]
fn frozen_legacy_client_contract_and_patch_blob_ids() {
    const LEGACY_STATES: [&str; 6] = ["launch", "held", "finished", "waiting", "withdrawn", "ran_locally"];
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();

    // 1. Both patch files must remain byte-identical to base.
    for (rel, expected_blob) in [
        (
            "integrations/t3/automatic.patch",
            "a817e9af732a748d9f09373fc941e5856f3c2ed7",
        ),
        (
            "integrations/t3/nightly.patch",
            "1399f9aa1dfe26b9e40fdcae6c9f560eea313bf6",
        ),
    ] {
        let out = std::process::Command::new("git")
            .args(["hash-object", rel])
            .current_dir(repo_root)
            .output()
            .unwrap();
        assert!(out.status.success(), "git hash-object {rel} failed");
        let got = String::from_utf8(out.stdout).unwrap().trim().to_owned();
        assert_eq!(got, expected_blob, "{rel} blob ID drifted");
    }

    // 2. Compare hand-written LEGACY_STATES against `const Reply = Schema.Union([...]);` in automatic.patch.
    let patch_text = std::fs::read_to_string(repo_root.join("integrations/t3/automatic.patch")).unwrap();
    let start = patch_text
        .find("+const Reply = Schema.Union([")
        .expect("Reply decoder missing from automatic.patch");
    let block = &patch_text[start..];
    let end = block.find("\n+]);").expect("end of Reply union missing");
    let reply_block = &block[..end];
    let mut parsed_states = Vec::new();
    let needle = "state: Schema.Literal(\"";
    let mut rest = reply_block;
    while let Some(idx) = rest.find(needle) {
        let after = &rest[idx + needle.len()..];
        let close = after.find('"').expect("unterminated Schema.Literal");
        parsed_states.push(&after[..close]);
        rest = &after[close + 1..];
    }
    assert_eq!(
        parsed_states,
        LEGACY_STATES.to_vec(),
        "automatic.patch Reply decoder states changed"
    );

    // Explicit `"allow_expired": null` must be refused at JSON parse time.
    assert!(serde_json::from_value::<Request>(json!({"op": "status", "key": "k", "allow_expired": null})).is_err());

    // 3. Drive every broker reply path without opt-in and verify every answer is in LEGACY_STATES.
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(500, false);

    let mut legacy_replies = Vec::new();
    // launch
    let r_launch = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k-exp", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    legacy_replies.push(("reserve launch", r_launch));
    // held (retry)
    let r_held = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k-exp", 10_100, false), 10_100)
            .unwrap(),
    )
    .unwrap();
    legacy_replies.push(("reserve held", r_held));
    // waiting
    let r_wait = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k-wait", 10_100, false), 10_100)
            .unwrap(),
    )
    .unwrap();
    legacy_replies.push(("reserve waiting", r_wait));
    // ran_locally
    let local_req = Request::Reserve {
        key: "k-local".into(),
        project: "example/repo".into(),
        model: "codex/example".into(),
        samples: match reserve_req("k-local", 10_100, false) {
            Request::Reserve { samples, .. } => samples,
            _ => unreachable!(),
        },
        local: Some("laptop".into()),
        allow_expired: None,
    };
    let r_local = serde_json::to_value(broker.apply_at(&path, &local_req, 10_100).unwrap()).unwrap();
    legacy_replies.push(("reserve local", r_local));
    // expired on first reserve retry (legacy client -> must be "withdrawn", NOT "expired" or "launch")
    let r_exp_first = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k-exp", 10_600, false), 10_600)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r_exp_first["state"], "withdrawn");
    legacy_replies.push(("reserve expired first", r_exp_first));
    // expired durable retry (legacy client -> "withdrawn")
    let r_exp_again = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k-exp", 10_600, false), 10_600)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r_exp_again["state"], "withdrawn");
    legacy_replies.push(("reserve expired durable", r_exp_again));
    // expired with explicit allow_expired=false -> "withdrawn"
    let r_exp_false = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::Status {
                    key: "k-exp".into(),
                    allow_expired: Some(false),
                },
                10_600,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r_exp_false["state"], "withdrawn");
    legacy_replies.push(("status expired false", r_exp_false));
    // finish
    broker
        .apply_at(&path, &reserve_req("k-fin", 10_600, false), 10_600)
        .unwrap();
    let r_fin = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::Finish {
                    key: "k-fin".into(),
                    child: "c-fin".into(),
                    fence: None,
                },
                10_650,
            )
            .unwrap(),
    )
    .unwrap();
    legacy_replies.push(("finish", r_fin));
    // not_started -> withdrawn
    broker
        .apply_at(&path, &reserve_req("k-wd", 10_700, false), 10_700)
        .unwrap();
    let r_wd = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::NotStarted {
                    key: "k-wd".into(),
                    environment: "east".into(),
                    fence: None,
                },
                10_750,
            )
            .unwrap(),
    )
    .unwrap();
    legacy_replies.push(("not_started", r_wd));
    // status on every stored state without opt-in
    broker
        .apply_at(&path, &reserve_req("k-live", 10_800, false), 10_800)
        .unwrap();
    for key in ["k-exp", "k-wait", "k-local", "k-fin", "k-wd", "k-live"] {
        let r = serde_json::to_value(
            broker
                .apply_at(
                    &path,
                    &Request::Status {
                        key: key.into(),
                        allow_expired: None,
                    },
                    10_800,
                )
                .unwrap(),
        )
        .unwrap();
        legacy_replies.push(("status", r));
    }

    for (label, reply) in &legacy_replies {
        let state = reply["state"].as_str().expect("missing state");
        assert!(
            LEGACY_STATES.contains(&state),
            "{label} returned non-legacy state {state:?}: {reply}"
        );
    }

    // Positive control: opt-in `allow_expired: true` returns `"expired"` with environment and fence.
    let opt_in_reserve = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req_opt_in("k-exp", 10_800, false), 10_800)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(opt_in_reserve["state"], "expired");
    assert_eq!(opt_in_reserve["environment"], "east");
    assert_eq!(opt_in_reserve["fence"], 1);
    let opt_in_status = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::Status {
                    key: "k-exp".into(),
                    allow_expired: Some(true),
                },
                10_800,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(opt_in_status["state"], "expired");
    assert_eq!(opt_in_status["fence"], 1);
}

/// Finding 4 (F3.5): Downgrade then re-upgrade. An older binary opens a migrated database and
/// inserts a live hold with NULL lease metadata. On the next write by the new broker, the row is
/// found and backfilled by the same safe rule even though all columns already exist, so it expires
/// normally one `hold_ttl_ms` later instead of becoming permanent.
#[test]
fn finding4_downgrade_null_rows_are_backfilled_on_reupgrade() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(500, false);

    // 1. New broker grants `first` at 10_000 (fence 1), expires it on write at 10_600.
    broker
        .apply_at(&path, &reserve_req("first", 10_000, false), 10_000)
        .unwrap();
    let exp = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req_opt_in("first", 10_600, false), 10_600)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(exp["state"], "expired");

    // 2. Simulate an older binary writing a live hold `second` with NULL lease columns.
    {
        let db = Connection::open(&path).unwrap();
        db.execute(
            "INSERT INTO requests (key, project, model, environment, child, evidence)
             VALUES ('second', 'example/repo', 'codex/example', 'east', NULL,
             '{\"now\": 10700, \"decision\": {\"target\": null, \"verdicts\": {\"east\": {\"free\": 1}}}}')",
            [],
        )
        .unwrap();
    }

    // 3. Re-upgraded broker runs a write (`third` waits because `second` holds east).
    let w3 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("third", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(w3["state"], "waiting");

    // `second` must have been backfilled at 11_000 with expires_at_ms=11_500 and fence=2.
    {
        let db = Connection::open(&path).unwrap();
        let row: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = db
            .query_row(
                "SELECT granted_ms, expires_at_ms, fence, expired_ms FROM requests WHERE key='second'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(row, (Some(11_000), Some(11_500), Some(2), None));
    }

    // 4. After TTL elapses (11_500), `second` expires and `third` claims east with fence 3.
    let g3 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("third", 11_500, false), 11_500)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g3["state"], "launch");
    assert_eq!(g3["fence"], 3);

    let board = broker.board(&path, Limit::default(), || Ok(11_500)).unwrap();
    assert_eq!(board.holds, BTreeMap::from([("third".into(), "east".into())]));
    assert_eq!(board.totals.held, 1);
    assert_eq!(board.totals.expired, 2);
}

/// Migrating an intermediate `ebd5116`-shaped database (has `granted_ms` and `fence`, lacks
/// `expires_at_ms` and `expired_ms`) preserves each hold's original `granted_ms + evidence.policy.hold_ttl_ms`
/// deadline and expires overdue holds cleanly. Schema and evidence shape taken from commit `ebd5116`.
#[test]
fn intermediate_ebd5116_schema_migrates_safely() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let ev_overdue = ebd5116_evidence("overdue", "east", 10_000, 1_000, serde_json::json!({}), 2);
    let ev_live = ebd5116_evidence("still-live", "west", 10_800, 1_000, serde_json::json!({"east": 1}), 2);
    let db = Connection::open(&path).unwrap();
    db.execute_batch(EBD5116_DDL).unwrap();
    db.execute(
        "INSERT INTO requests VALUES ('overdue', 'example/repo', 'codex/example', 'east', NULL, ?1, 10000, 1)",
        [ev_overdue],
    )
    .unwrap();
    db.execute(
        "INSERT INTO requests VALUES ('still-live', 'example/repo', 'codex/example', 'west', NULL, ?1, 10800, 2)",
        [ev_live],
    )
    .unwrap();
    drop(db);

    let broker = short_ttl_broker(1_000, true);
    // At 11_100: `overdue` (deadline 11_000) is reclaimed for `next` (fence 3); `still-live` (deadline 11_800) stays held.
    let g = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("next", 11_100, true), 11_100)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g["state"], "launch");
    assert_eq!(g["target"]["environmentId"], "east");
    assert_eq!(g["fence"], 3);

    let db = Connection::open(&path).unwrap();
    let overdue_row: (Option<i64>, Option<i64>, Option<i64>) = db
        .query_row(
            "SELECT expires_at_ms, fence, expired_ms FROM requests WHERE key='overdue'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(overdue_row, (Some(11_000), Some(1), Some(11_100)));
    let live_row: (Option<i64>, Option<i64>, Option<i64>) = db
        .query_row(
            "SELECT expires_at_ms, fence, expired_ms FROM requests WHERE key='still-live'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(live_row, (Some(11_800), Some(2), None));
}

/// Exact DDL written by intermediate commit `ebd5116` (`git show ebd5116:crates/fleet-sched/src/service/threads.rs`).
const EBD5116_DDL: &str = r#"
CREATE TABLE requests (
    key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
    environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL,
    granted_ms INTEGER, fence INTEGER
);
CREATE TABLE withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));
"#;

/// Builds a grant evidence JSON matching what commit `ebd5116` writes in `evidence_of`.
fn ebd5116_evidence(
    key: &str,
    env: &str,
    now: u64,
    hold_ttl_ms: u64,
    held: serde_json::Value,
    host_limit: u32,
) -> String {
    let mut envs = serde_json::Map::new();
    envs.insert(
        "east".into(),
        serde_json::json!({
            "limit": 1, "protect_cores": 0, "protect_mb": 0, "projects": ["example/repo"]
        }),
    );
    if host_limit > 1 {
        envs.insert(
            "west".into(),
            serde_json::json!({
                "limit": 1, "protect_cores": 0, "protect_mb": 0, "projects": ["example/repo"]
            }),
        );
    }
    serde_json::json!({
        "request": {
            "op": "reserve", "key": key, "project": "example/repo", "model": "codex/example",
            "samples": {}
        },
        "policy": {
            "cores_per_thread": 1,
            "mb_per_thread": 1000,
            "hold_ttl_ms": hold_ttl_ms,
            "providers": { "codex": host_limit },
            "hosts": { "rack": { "limit": host_limit, "environments": envs } }
        },
        "held": held,
        "provider_held": held,
        "now": now,
        "stale_ms": 1000,
        "decision": {
            "target": {
                "environmentId": env,
                "projectId": "remote",
                "providerInstanceId": "codex",
                "model": "example"
            },
            "verdicts": { env: { "free": 1 } }
        }
    })
    .to_string()
}

/// Item 1 regression (reviewer's `migration.py` & `firstreport.py`):
/// Intermediate `ebd5116` store has `a` granted under 200 ms TTL, expired and reclaimed for `b`.
/// Upgrading with a 60_000 ms TTL must NEVER revive `a`:
/// - Board before any write shows only `b` held (`a` is `expired`), and writes nothing.
/// - First-operation `finish("a")` is refused ("This hold has expired.") and leaves DB bytes unchanged.
/// - First write backfills `a` with its original 200 ms deadline (`granted_ms + 200`) and stamps `expired_ms`.
/// - Opening/migrating a second time is idempotent.
#[test]
fn item1_intermediate_upgrade_with_longer_ttl_never_revives_reclaimed_hold() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(EBD5116_DDL).unwrap();
        // Shape from commit `ebd5116`: `a` granted at 10_000 with TTL 200 (deadline 10_200),
        // expired and reclaimed by `b` at 10_320 with TTL 200 (deadline 10_520, held={}).
        db.execute(
            "INSERT INTO requests VALUES ('a', 'example/repo', 'codex/example', 'east', NULL, ?1, 10000, 1)",
            [ebd5116_evidence("a", "east", 10_000, 200, serde_json::json!({}), 1)],
        )
        .unwrap();
        db.execute(
            "INSERT INTO requests VALUES ('b', 'example/repo', 'codex/example', 'east', NULL, ?1, 10320, 2)",
            [ebd5116_evidence("b", "east", 10_320, 200, serde_json::json!({}), 1)],
        )
        .unwrap();
    }

    let upgraded = short_ttl_broker(60_000, false);
    let before_bytes = std::fs::read(&path).unwrap();

    // 1. Read-only board BEFORE any write at t=10_400 shows ONLY `b` held (`a` is expired).
    let board = upgraded.board(&path, Limit::default(), || Ok(10_400)).unwrap();
    assert_eq!(board.holds, BTreeMap::from([("b".into(), "east".into())]));
    assert_eq!(board.totals.held, 1);
    assert_eq!(board.totals.expired, 1);
    assert_eq!(std::fs::read(&path).unwrap(), before_bytes, "board read mutated store");

    // Status on `a` before any write also reports expired (or withdrawn for legacy callers) without writing.
    let status_legacy = serde_json::to_value(
        upgraded
            .apply_at(
                &path,
                &Request::Status {
                    key: "a".into(),
                    allow_expired: None,
                },
                10_400,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status_legacy["state"], "withdrawn");
    let status_opt_in = serde_json::to_value(
        upgraded
            .apply_at(
                &path,
                &Request::Status {
                    key: "a".into(),
                    allow_expired: Some(true),
                },
                10_400,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status_opt_in["state"], "expired");
    assert_eq!(std::fs::read(&path).unwrap(), before_bytes, "status mutated store");

    // 2. First-operation late `finish("a")` is REFUSED and writes nothing.
    let first_err = upgraded
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            10_400,
        )
        .unwrap_err();
    assert!(first_err.message.contains("expired"), "{}", first_err.message);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before_bytes,
        "refused first-op finish mutated store"
    );

    // 3. First write (`reserve("c")`) waits because `b` still holds east, backfills `a` and `b`
    // with their ORIGINAL 200 ms deadlines (NOT 60_000 ms), and durably stamps `a` expired.
    let c = serde_json::to_value(
        upgraded
            .apply_at(&path, &reserve_req("c", 10_400, false), 10_400)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(c["state"], "waiting");

    {
        let db = Connection::open(&path).unwrap();
        let a_row: (i64, i64, Option<i64>) = db
            .query_row(
                "SELECT expires_at_ms - granted_ms, fence, expired_ms FROM requests WHERE key='a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(a_row, (200, 1, Some(10_400)));
        let b_row: (i64, i64, Option<i64>) = db
            .query_row(
                "SELECT expires_at_ms - granted_ms, fence, expired_ms FROM requests WHERE key='b'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(b_row, (200, 2, None));
    }

    // Late finish for `a` after migration is still refused and leaves bytes untouched.
    let after_write_bytes = std::fs::read(&path).unwrap();
    let late_err = upgraded
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            10_400,
        )
        .unwrap_err();
    assert!(late_err.message.contains("expired"), "{}", late_err.message);
    assert_eq!(std::fs::read(&path).unwrap(), after_write_bytes);

    // 4. Idempotence: reopening the migrated database changes nothing.
    let reopened = short_ttl_broker(60_000, false);
    let board2 = reopened.board(&path, Limit::default(), || Ok(10_400)).unwrap();
    assert_eq!(board2.holds, BTreeMap::from([("b".into(), "east".into())]));
    assert_eq!(board2.totals.expired, 1);
    assert_eq!(std::fs::read(&path).unwrap(), after_write_bytes);
}

/// Item 1 regression (reviewer's `shorten.py`):
/// Intermediate `ebd5116` store has `a` granted under 60_000 ms TTL. Upgrading with a shorter
/// 200 ms TTL must preserve `a`'s original 60_000 ms deadline so `a` is NOT evicted early and
/// its timely `finish` succeeds.
#[test]
fn item1_intermediate_upgrade_with_shorter_ttl_keeps_original_deadline() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(EBD5116_DDL).unwrap();
        db.execute(
            "INSERT INTO requests VALUES ('a', 'example/repo', 'codex/example', 'east', NULL, ?1, 10000, 1)",
            [ebd5116_evidence("a", "east", 10_000, 60_000, serde_json::json!({}), 1)],
        )
        .unwrap();
    }

    let shorter = short_ttl_broker(200, false);
    // At t=10_320 (> 10_200 under new TTL, but << 70_000 under original TTL):
    let board_before = shorter.board(&path, Limit::default(), || Ok(10_320)).unwrap();
    assert_eq!(board_before.holds, BTreeMap::from([("a".into(), "east".into())]));

    // `reserve("b")` must NOT evict `a`; it answers `waiting` and backfills `a` with 60_000 ms TTL.
    let b = serde_json::to_value(
        shorter
            .apply_at(&path, &reserve_req("b", 10_320, false), 10_320)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(b["state"], "waiting");
    {
        let db = Connection::open(&path).unwrap();
        let a_row: (i64, Option<i64>) = db
            .query_row(
                "SELECT expires_at_ms - granted_ms, expired_ms FROM requests WHERE key='a'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(a_row, (60_000, None));
    }

    // Timely `finish("a")` succeeds.
    let done = serde_json::to_value(
        shorter
            .apply_at(
                &path,
                &Request::Finish {
                    key: "a".into(),
                    child: "child-a".into(),
                    fence: Some(Fence(1)),
                },
                10_400,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(done["state"], "finished");
    assert_eq!(done["child"], "child-a");
}

/// Item 1 regression: an intermediate database whose hold has unusable evidence (missing or invalid
/// `policy.hold_ttl_ms`) must fail closed on every read and write, naming the affected key and
/// offline reconciliation command, leaving database bytes completely unchanged.
#[test]
fn item1_intermediate_unusable_evidence_fails_closed_without_writing() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(EBD5116_DDL).unwrap();
        // Missing `policy.hold_ttl_ms` (e.g., a pre-lease row backfilled by `ebd5116` without policy TTL).
        db.execute(
            "INSERT INTO requests VALUES ('mystery', 'example/repo', 'codex/example', 'east', NULL,
             '{\"now\": 10000, \"decision\": {\"target\": null, \"verdicts\": {\"east\": {\"free\": 1}}}}',
             10000, 1)",
            [],
        )
        .unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let broker = short_ttl_broker(60_000, false);

    let board_err = broker.board(&path, Limit::default(), || Ok(10_500)).unwrap_err();
    assert_eq!(board_err.status, axum::http::StatusCode::CONFLICT);
    assert!(board_err.message.contains("mystery"), "{}", board_err.message);
    assert!(
        board_err.message.contains("thread-store reconcile"),
        "{}",
        board_err.message
    );

    for req in [
        reserve_req("next", 10_500, false),
        Request::Status {
            key: "mystery".into(),
            allow_expired: Some(true),
        },
        Request::Finish {
            key: "mystery".into(),
            child: "child-m".into(),
            fence: Some(Fence(1)),
        },
    ] {
        let err = broker.apply_at(&path, &req, 10_500).unwrap_err();
        assert_eq!(err.status, axum::http::StatusCode::CONFLICT);
        assert!(err.message.contains("mystery"), "{}", err.message);
        assert!(err.message.contains("thread-store reconcile"), "{}", err.message);
    }
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "fail-closed refusal mutated database bytes"
    );
}

/// Item 1 regression: an intermediate database with ambiguous over-capacity holds (e.g., `a`
/// granted with 60_000 ms TTL, then reclaimed under a shorter TTL for `b`, so both look live on
/// a 1-slot environment) fails closed without writing, and `reconcile_store` dry-run + `--apply`
/// resolves it cleanly and idempotently.
#[test]
fn item1_intermediate_ambiguous_holds_fail_closed_and_reconcile_offline() {
    use super::super::threads_admin::{ReconcileOptions, reconcile_store};

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    {
        let db = Connection::open(&path).unwrap();
        db.execute_batch(EBD5116_DDL).unwrap();
        // `a` recorded 60_000 ms TTL, then `ebd5116` restarted with 200 ms TTL and reclaimed east
        // for `b` at 10_320 (held={}). At t=10_400 both look live on 1-slot `east`.
        db.execute(
            "INSERT INTO requests VALUES ('a', 'example/repo', 'codex/example', 'east', NULL, ?1, 10000, 1)",
            [ebd5116_evidence("a", "east", 10_000, 60_000, serde_json::json!({}), 1)],
        )
        .unwrap();
        db.execute(
            "INSERT INTO requests VALUES ('b', 'example/repo', 'codex/example', 'east', NULL, ?1, 10320, 60000)",
            [ebd5116_evidence("b", "east", 10_320, 60_000, serde_json::json!({}), 1)],
        )
        .unwrap();
        // Fix `b`'s fence to 2.
        db.execute("UPDATE requests SET fence=2 WHERE key='b'", []).unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let broker = short_ttl_broker(60_000, false);

    // Broker fails closed on both read and write, naming both `a` and `b`.
    let board_err = broker.board(&path, Limit::default(), || Ok(10_400)).unwrap_err();
    assert_eq!(board_err.status, axum::http::StatusCode::CONFLICT);
    assert!(board_err.message.contains("a"), "{}", board_err.message);
    assert!(board_err.message.contains("b"), "{}", board_err.message);
    let write_err = broker
        .apply_at(&path, &reserve_req("c", 10_400, false), 10_400)
        .unwrap_err();
    assert_eq!(write_err.status, axum::http::StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // Offline reconcile refuses while `serve.lock` is held.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.path().join("serve.lock"))
        .unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    let lock_err = reconcile_store(folder.path(), &broker.policy, &ReconcileOptions::default(), 10_400).unwrap_err();
    assert!(lock_err.to_string().contains("Stop fleet serve"), "{lock_err}");
    drop(lock);

    // Dry run lists both ambiguous holds and writes nothing.
    let dry = reconcile_store(folder.path(), &broker.policy, &ReconcileOptions::default(), 10_400).unwrap();
    assert!(!dry.applied);
    assert_eq!(dry.affected_keys, vec!["a".to_owned(), "b".to_owned()]);
    assert!(!dry.reasons.is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), before, "dry run mutated store");

    // `--apply` without naming every ambiguous key refuses to guess and writes nothing.
    let guess_err = reconcile_store(
        folder.path(),
        &broker.policy,
        &ReconcileOptions {
            apply: true,
            expire: BTreeSet::from(["a".into()]),
            keep_live: BTreeSet::new(),
        },
        10_400,
    )
    .unwrap_err();
    assert!(guess_err.to_string().contains("Refusing to guess"), "{guess_err}");
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // `--apply` trying to keep BOTH live on a 1-slot env is also refused.
    let cap_err = reconcile_store(
        folder.path(),
        &broker.policy,
        &ReconcileOptions {
            apply: true,
            expire: BTreeSet::new(),
            keep_live: BTreeSet::from(["a".into(), "b".into()]),
        },
        10_400,
    )
    .unwrap_err();
    assert!(cap_err.to_string().contains("would exceed limit"), "{cap_err}");
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // Operator explicitly marks `a` expired and keeps `b` live.
    let applied = reconcile_store(
        folder.path(),
        &broker.policy,
        &ReconcileOptions {
            apply: true,
            expire: BTreeSet::from(["a".into()]),
            keep_live: BTreeSet::from(["b".into()]),
        },
        10_400,
    )
    .unwrap();
    assert!(applied.applied);
    assert_eq!(applied.expired_keys, vec!["a".to_owned()]);
    assert_eq!(applied.kept_live_keys, vec!["b".to_owned()]);

    // Re-running reconcile --apply is idempotent (no further changes).
    let after_apply = std::fs::read(&path).unwrap();
    let second = reconcile_store(
        folder.path(),
        &broker.policy,
        &ReconcileOptions {
            apply: true,
            expire: BTreeSet::new(),
            keep_live: BTreeSet::new(),
        },
        10_400,
    )
    .unwrap();
    assert!(!second.applied);
    assert_eq!(std::fs::read(&path).unwrap(), after_apply);

    // Broker now serves cleanly: `a` is durably expired (finish refused), `b` finishes cleanly.
    let board = broker.board(&path, Limit::default(), || Ok(10_400)).unwrap();
    assert_eq!(board.holds, BTreeMap::from([("b".into(), "east".into())]));
    assert_eq!(board.totals.expired, 1);
    let err_a = broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            10_400,
        )
        .unwrap_err();
    assert!(err_a.message.contains("expired"), "{}", err_a.message);
    let ok_b = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::Finish {
                    key: "b".into(),
                    child: "child-b".into(),
                    fence: Some(Fence(2)),
                },
                10_400,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ok_b["state"], "finished");
}

/// Item 2 regression: `prepare_downgrade` lists stamped expired holds in dry run without writing,
/// refuses while live holds remain, and with `--apply` records stamped expired rows in `withdrawn`
/// so a pre-lease broker counts zero holds and refuses late finishes.
#[test]
fn item2_prepare_downgrade_clears_stamped_expired_rows_for_pre_lease_broker() {
    use super::super::threads_admin::prepare_downgrade;

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(500, false);

    // 1. Grant `first`, let it expire and stamp it when `second` reclaims east.
    broker
        .apply_at(&path, &reserve_req("first", 10_000, false), 10_000)
        .unwrap();
    let g2 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("second", 10_600, false), 10_600)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g2["state"], "launch");

    // Pre-lease query (ignores `expired_ms`): sees BOTH `first` and `second` as held.
    let pre_lease_held = |p: &Path| -> Vec<String> {
        let db = Connection::open(p).unwrap();
        db.prepare(
            "SELECT key FROM requests
             WHERE environment IS NOT NULL AND child IS NULL
               AND NOT EXISTS (SELECT 1 FROM withdrawn WHERE withdrawn.key = requests.key)
             ORDER BY key",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    assert_eq!(pre_lease_held(&path), vec!["first".to_owned(), "second".to_owned()]);

    // Dry run reports both live hold (`second`) and stamped expired (`first`), writes nothing.
    let before = std::fs::read(&path).unwrap();
    let dry = prepare_downgrade(folder.path(), false).unwrap();
    assert!(!dry.applied);
    assert_eq!(dry.live_holds, vec!["second".to_owned()]);
    assert_eq!(dry.stamped_expired_keys, vec!["first".to_owned()]);
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // `--apply` refuses while live hold `second` remains, writes nothing.
    let live_err = prepare_downgrade(folder.path(), true).unwrap_err();
    assert!(live_err.to_string().contains("second"), "{live_err}");
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // Finish `second` so zero live holds remain. Still, pre-lease query counts `first`!
    broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "second".into(),
                child: "child-second".into(),
                fence: Some(Fence(2)),
            },
            10_700,
        )
        .unwrap();
    assert_eq!(pre_lease_held(&path), vec!["first".to_owned()]);

    // Now `--apply` records `first` in `withdrawn`.
    let applied = prepare_downgrade(folder.path(), true).unwrap();
    assert!(applied.applied);
    assert_eq!(applied.withdrawn_keys, vec!["first".to_owned()]);
    assert!(
        pre_lease_held(&path).is_empty(),
        "pre-lease broker still sees held rows after prepare-downgrade"
    );

    // Re-running `--apply` is idempotent and leaves DB bytes unchanged.
    let after = std::fs::read(&path).unwrap();
    let second_run = prepare_downgrade(folder.path(), true).unwrap();
    assert!(!second_run.applied);
    assert!(second_run.withdrawn_keys.is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), after);
}

fn skew_broker(hold_ttl_ms: u64, max_clock_skew_ms: u64, two_envs: bool) -> Broker {
    let mut b = short_ttl_broker(hold_ttl_ms, two_envs);
    b.policy.max_clock_skew_ms = std::num::NonZeroU64::new(max_clock_skew_ms).unwrap();
    b
}

/// Captures tracing log output inside a closure without mutating global subscribers.
fn capture_tracing<F: FnOnce() -> R, R>(f: F) -> (R, String) {
    use std::io::Write;
    use std::sync::Mutex;

    #[derive(Clone)]
    struct BufWriter(Arc<Mutex<Vec<u8>>>);
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for BufWriter {
        type Writer = GuardWriter;
        fn make_writer(&'a self) -> Self::Writer {
            GuardWriter(Arc::clone(&self.0))
        }
    }
    struct GuardWriter(Arc<Mutex<Vec<u8>>>);
    impl Write for GuardWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let buf = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(BufWriter(Arc::clone(&buf)))
        .finish();
    let result = tracing::subscriber::with_default(subscriber, f);
    let logs = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    (result, logs)
}

/// Item 3 regression: positive clock skew is exposed on `Board.clock_skew_ms` and logs a `WARN`
/// when `high_water_ms - wall_now_ms > max_clock_skew_ms`.
#[test]
fn item3_clock_skew_exposed_on_board_and_logs_warning_above_threshold() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = skew_broker(1_000, 5_000, false);

    // Commit a grant at t=10_000 -> broker_clock.high_water_ms = 10_000.
    broker
        .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
        .unwrap();

    // At wall=10_000 (skew 0) and wall=5_000 (skew 5_000 == threshold): no warning.
    let (b_sync, logs_sync) = capture_tracing(|| broker.board(&path, Limit::default(), || Ok(10_000)).unwrap());
    assert_eq!(b_sync.clock_skew_ms, 0);
    assert!(logs_sync.is_empty(), "unexpected warning at 0 skew: {logs_sync}");

    let (b_at_limit, logs_at_limit) = capture_tracing(|| broker.board(&path, Limit::default(), || Ok(5_000)).unwrap());
    assert_eq!(b_at_limit.clock_skew_ms, 5_000);
    assert!(
        logs_at_limit.is_empty(),
        "unexpected warning at threshold: {logs_at_limit}"
    );

    // At wall=4_000 (skew 6_000 > 5_000): board reports clock_skew_ms=6_000 and logs WARN.
    let (b_over, logs_over) = capture_tracing(|| broker.board(&path, Limit::default(), || Ok(4_000)).unwrap());
    assert_eq!(b_over.clock_skew_ms, 6_000);
    assert_eq!(b_over.now_ms, 10_000);
    assert!(logs_over.contains("WARN"), "missing WARN log: {logs_over}");
    assert!(logs_over.contains("clock_skew_ms=6000"), "{logs_over}");
    assert!(logs_over.contains("reset-clock"), "{logs_over}");
}

/// Item 3 regression: when `high_water_ms - wall_now_ms > max_clock_skew_ms`, the broker refuses
/// new grants (even with future-synchronized samples) answering `waiting` or `ran_locally` with
/// `evidence.clock_skew`, while still refusing late reports and never reviving expired holds.
#[test]
fn item3_clock_skew_beyond_threshold_refuses_new_grants_with_evidence_and_never_revives() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = skew_broker(1_000, 5_000, true);

    // Grant `a` at 10_000 (deadline 11_000), then advance clock to 100_000 and durably expire `a`.
    broker.apply_at(&path, &reserve_req("a", 10_000, true), 10_000).unwrap();
    let exp = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req_opt_in("a", 100_000, true), 100_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(exp["state"], "expired");

    // Also grant `live` at 100_000 (deadline 101_000) on east while clock is still 100_000.
    let gl = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("live", 100_000, true), 100_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(gl["state"], "launch");
    assert_eq!(gl["target"]["environmentId"], "east");

    // Wall clock drops back to 10_500 (skew = 89_500 > 5_000).
    // Even if a caller sends samples synchronized to the future mark (100_000), new grants are refused!
    let (plain_resp, logs) = capture_tracing(|| {
        serde_json::to_value(
            broker
                .apply_at(&path, &reserve_req("sync-attack", 100_000, true), 10_500)
                .unwrap(),
        )
        .unwrap()
    });
    assert_eq!(plain_resp["state"], "waiting", "{plain_resp}");
    assert_eq!(plain_resp["verdicts"]["west"], "stale", "{plain_resp}");
    assert_eq!(plain_resp["evidence"]["clock_skew"]["skew_ms"], 89_500, "{plain_resp}");
    assert_eq!(
        plain_resp["evidence"]["clock_skew"]["max_clock_skew_ms"], 5_000,
        "{plain_resp}"
    );
    assert!(logs.contains("WARN"), "missing WARN on write: {logs}");

    // Stored evidence returned by `status` also explains the clock-skew refusal.
    let st = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::Status {
                    key: "sync-attack".into(),
                    allow_expired: Some(true),
                },
                10_500,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(st["evidence"]["clock_skew"]["skew_ms"], 89_500, "{st}");

    // With `local`, the broker answers `ran_locally`, holds nothing, and includes clock_skew evidence.
    let local_resp = serde_json::to_value(
        broker
            .apply_at(&path, &local_reserve_req("local-skew", 100_000, "laptop"), 10_500)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(local_resp["state"], "ran_locally", "{local_resp}");
    assert_eq!(local_resp["evidence"]["clock_skew"]["skew_ms"], 89_500, "{local_resp}");

    // Late finish on expired `a` is still refused without modifying DB bytes.
    let snap = std::fs::read(&path).unwrap();
    let late_err = broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            10_500,
        )
        .unwrap_err();
    assert!(late_err.message.contains("expired"), "{}", late_err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap);

    // Finishing still-live hold `live` (deadline 101_000 > 100_000) still works to release capacity.
    let done = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::Finish {
                    key: "live".into(),
                    child: "child-live".into(),
                    fence: Some(Fence(2)),
                },
                10_500,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(done["state"], "finished", "{done}");
}

/// Item 3 regression: offline `reset_clock` dry-run shows mark, wall clock, and mark-dependent
/// holds without writing; `--apply` resets `high_water_ms` to wall clock; and a stamped expired
/// hold STAYS EXPIRED after the reset even when wall clock is earlier than its original deadline.
#[test]
fn item3_reset_clock_dry_run_applied_and_stamped_hold_stays_expired() {
    use super::super::threads_admin::reset_clock;

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = skew_broker(1_000, 5_000, true);

    // 1. Grant `a` at 10_000 (deadline 11_000).
    broker.apply_at(&path, &reserve_req("a", 10_000, true), 10_000).unwrap();
    // 2. Clock jumps to 100_000; `b` reclaims east (stamps `a.expired_ms = 100_000`, sets mark = 100_000,
    //    gives `b` granted_ms = 100_000, expires_at_ms = 101_000).
    let gb = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("b", 100_000, true), 100_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(gb["state"], "launch");
    assert_eq!(gb["target"]["environmentId"], "east");

    // 3. Wall clock recovers to 10_500 (BEFORE `a`'s original deadline 11_000!).
    let before = std::fs::read(&path).unwrap();

    // Refuses while `serve.lock` is held.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.path().join("serve.lock"))
        .unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
    assert!(reset_clock(folder.path(), &broker.policy, false, 10_500).is_err());
    drop(lock);

    // Dry run reports mark, wall clock, skew, stamped expired count, and dependent hold `b`, writing nothing.
    let dry = reset_clock(folder.path(), &broker.policy, false, 10_500).unwrap();
    assert!(!dry.applied);
    assert_eq!(dry.previous_high_water_ms, Some(100_000));
    assert_eq!(dry.wall_now_ms, 10_500);
    assert_eq!(dry.clock_skew_ms, 89_500);
    assert_eq!(dry.stamped_expired_count, 1);
    assert_eq!(dry.dependent_holds.len(), 1);
    assert_eq!(dry.dependent_holds[0].key, "b");
    assert_eq!(std::fs::read(&path).unwrap(), before, "dry run modified store");

    // Apply resets `high_water_ms` to `10_500`.
    let applied = reset_clock(folder.path(), &broker.policy, true, 10_500).unwrap();
    assert!(applied.applied);
    assert_eq!(applied.previous_high_water_ms, Some(100_000));
    assert_eq!(applied.new_high_water_ms, Some(10_500));

    // Re-running `--apply` is idempotent and leaves bytes unchanged.
    let after = std::fs::read(&path).unwrap();
    let again = reset_clock(folder.path(), &broker.policy, true, 10_500).unwrap();
    assert!(!again.applied);
    assert_eq!(std::fs::read(&path).unwrap(), after);

    // CRITICAL: After mark reset to 10_500 (< a's original deadline 11_000), stamped hold `a`
    // STAYS EXPIRED on board, status, reserve, and finish!
    let board = broker.board(&path, Limit::default(), || Ok(10_500)).unwrap();
    assert_eq!(board.clock_skew_ms, 0);
    assert_eq!(board.now_ms, 10_500);
    assert_eq!(board.totals.expired, 1);
    assert_eq!(board.holds, BTreeMap::from([("b".into(), "east".into())]));
    assert!(!board.holds.contains_key("a"));

    let st_a = serde_json::to_value(
        broker
            .apply_at(
                &path,
                &Request::Status {
                    key: "a".into(),
                    allow_expired: Some(true),
                },
                10_500,
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(st_a["state"], "expired");

    let snap = std::fs::read(&path).unwrap();
    let err_a = broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            10_500,
        )
        .unwrap_err();
    assert!(err_a.message.contains("expired"), "{}", err_a.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap);

    // And new grants at real wall time (10_500) now succeed on `west`!
    let fresh = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("fresh", 10_500, true), 10_500)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(fresh["state"], "launch", "{fresh}");
    assert_eq!(fresh["target"]["environmentId"], "west");
}

/// Item 3 safety check: if `broker_clock` was pushed ahead without a subsequent write (so a hold's
/// deadline passed the mark without being stamped yet), `reset_clock --apply` stamps that hold
/// expired in the same transaction so lowering the mark cannot revive it.
#[test]
fn item3_reset_clock_stamps_past_mark_unstamped_hold_so_it_never_revives() {
    use super::super::threads_admin::reset_clock;

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = skew_broker(1_000, 5_000, false);

    // Grant `a` at 10_000 (deadline 11_000), then simulate `broker_clock` jumped to 100_000 directly.
    broker
        .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
        .unwrap();
    {
        let db = Connection::open(&path).unwrap();
        db.execute("UPDATE broker_clock SET high_water_ms = 100000 WHERE id = 1", [])
            .unwrap();
    }
    // Refused finish saw `a` expired at 100_000 and left `expired_ms` NULL.
    assert!(
        broker
            .apply_at(
                &path,
                &Request::Finish {
                    key: "a".into(),
                    child: "child-a".into(),
                    fence: Some(Fence(1)),
                },
                10_500,
            )
            .is_err()
    );

    // Reset clock at 10_500: dry run flags `a` in `past_mark_unstamped_keys`; apply stamps `a` expired.
    let dry = reset_clock(folder.path(), &broker.policy, false, 10_500).unwrap();
    assert_eq!(dry.past_mark_unstamped_keys, vec!["a".to_owned()]);
    let applied = reset_clock(folder.path(), &broker.policy, true, 10_500).unwrap();
    assert!(applied.applied);
    assert_eq!(applied.past_mark_unstamped_keys, vec!["a".to_owned()]);

    // `a` stays expired even at wall=10_500 (< original deadline 11_000).
    let err = broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            10_500,
        )
        .unwrap_err();
    assert!(err.message.contains("expired"), "{}", err.message);
}

// --- F3.6: Counterexample trace replays for every failing ThreadPlacement.tla config ---

fn local_reserve_req(key: &str, now: u64, local_env: &str) -> Request {
    match reserve_req(key, now, false) {
        Request::Reserve {
            key,
            project,
            model,
            samples,
            ..
        } => Request::Reserve {
            key,
            project,
            model,
            samples,
            local: Some(local_env.into()),
            allow_expired: None,
        },
        _ => unreachable!(),
    }
}

/// Replay of `ThreadPlacementSplit.cfg` (violates `HostBound`):
/// Trace: Grant("a") -> Grant("b"). Implementation refuses second grant (answers waiting).
#[test]
fn replay_thread_placement_split() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    let ga = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ga["state"], "launch");
    let gb = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("b", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(gb["state"], "waiting");
    let board = broker.board(&path, Limit::default(), || Ok(10_000)).unwrap();
    assert_eq!(board.holds.len(), 1);
}

/// Replay of `ThreadPlacementStale.cfg` (violates `FreshOnly`):
/// Trace: ChangeCapacity (unready/stale sample) -> Grant("a"). Implementation refuses grant.
#[test]
fn replay_thread_placement_stale() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    // Sample timestamp 8_000 is stale at now=10_000 (stale_ms=1_000).
    let ga = serde_json::to_value(broker.apply_at(&path, &reserve_req("a", 8_000, false), 10_000).unwrap()).unwrap();
    assert_eq!(ga["state"], "waiting");
    assert_eq!(ga["verdicts"]["east"], "stale");
    let board = broker.board(&path, Limit::default(), || Ok(10_000)).unwrap();
    assert!(board.holds.is_empty());
}

/// Replay of `ThreadPlacementLost.cfg` (violates `OneGrant`):
/// Trace: Grant("a") -> Restart -> Grant("a"). Implementation returns held, never a second launch.
#[test]
fn replay_thread_placement_lost() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker1 = short_ttl_broker(1_000, false);
    assert_eq!(
        serde_json::to_value(
            broker1
                .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
                .unwrap()
        )
        .unwrap()["state"],
        "launch"
    );
    let broker2 = short_ttl_broker(1_000, false);
    let retry = serde_json::to_value(
        broker2
            .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(retry["state"], "held");
}

/// Replay of `ThreadPlacementRedecide.cfg` (violates `TerminalStays`):
/// Trace: KeepLocal("a") -> Grant("a"). Implementation keeps ran_locally and never grants.
#[test]
fn replay_thread_placement_redecide() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    let local = serde_json::to_value(
        broker
            .apply_at(&path, &local_reserve_req("a", 10_000, "east"), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(local["state"], "ran_locally");
    let retry = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(retry["state"], "ran_locally");
    assert!(
        broker
            .board(&path, Limit::default(), || Ok(10_000))
            .unwrap()
            .holds
            .is_empty()
    );
}

/// Replay of `ThreadPlacementSteal.cfg` (violates `LocalNeverLaunched`):
/// Trace: Grant("a") -> KeepLocal("a"). Implementation keeps held and never steals into ran_locally.
#[test]
fn replay_thread_placement_steal() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    assert_eq!(
        serde_json::to_value(
            broker
                .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
                .unwrap()
        )
        .unwrap()["state"],
        "launch"
    );
    let steal = serde_json::to_value(
        broker
            .apply_at(&path, &local_reserve_req("a", 10_000, "laptop"), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(steal["state"], "held");
    let board = broker.board(&path, Limit::default(), || Ok(10_000)).unwrap();
    assert_eq!(board.holds, BTreeMap::from([("a".into(), "east".into())]));
    assert_eq!(board.totals.ran_locally, 0);
}

/// Replay of `ThreadPlacementRevive.cfg` (violates `ExpiredNeverRevived`):
/// Trace: Grant("a") -> StepClock(1) -> Expire("a") -> Grant("a"). Implementation never re-grants.
#[test]
fn replay_thread_placement_revive() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    assert_eq!(
        serde_json::to_value(
            broker
                .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
                .unwrap()
        )
        .unwrap()["state"],
        "launch"
    );
    let exp = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req_opt_in("a", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(exp["state"], "expired");
    let retry = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req_opt_in("a", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(retry["state"], "expired");
    assert!(
        broker
            .board(&path, Limit::default(), || Ok(11_000))
            .unwrap()
            .holds
            .is_empty()
    );
}

/// Replay of `ThreadPlacementStaleReport.cfg` (violates `StaleReportRefused`):
/// Trace: Grant("a") [fence=1] -> Finish("a", fence=0). Refused without mutating database bytes.
#[test]
fn replay_thread_placement_stale_report() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    assert_eq!(
        serde_json::to_value(
            broker
                .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
                .unwrap()
        )
        .unwrap()["fence"],
        1
    );
    let snap = std::fs::read(&path).unwrap();
    let err = broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(0)),
            },
            10_000,
        )
        .unwrap_err();
    assert!(err.message.contains("stale fence"), "{}", err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap);
}

/// Replay of `ThreadPlacementNoFence.cfg` (violates `FenceMonotonic`):
/// Trace: Grant("a") -> Finish("a", 1) -> Grant("b"). Implementation mints fence 2 > 1.
#[test]
fn replay_thread_placement_no_fence() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    let ga = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    let fa = ga["fence"].as_u64().unwrap();
    broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(fa)),
            },
            10_000,
        )
        .unwrap();
    let gb = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("b", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    let fb = gb["fence"].as_u64().unwrap();
    assert!(fb > fa, "expected fence {fb} > {fa}");
}

/// Replay of `ThreadPlacementRecomputeClock.cfg` (violates `ExpiredNeverRevived`):
/// Trace: Grant("a") at t=0 -> StepClock(1) -> Expire("a") -> StepClock(0).
/// Implementation keeps "a" durably expired and refuses late finish without mutating bytes.
#[test]
fn replay_thread_placement_recompute_clock() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    broker
        .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
        .unwrap();
    let exp = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req_opt_in("a", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(exp["state"], "expired");

    // Step clock back to 10_000.
    let board = broker.board(&path, Limit::default(), || Ok(10_000)).unwrap();
    assert!(board.holds.is_empty());
    assert_eq!(board.totals.expired, 1);
    let snap = std::fs::read(&path).unwrap();
    let err = broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            10_000,
        )
        .unwrap_err();
    assert!(err.message.contains("expired"), "{}", err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap);
}

/// Replay of `ThreadPlacementRecomputeTtl.cfg` (violates `ExpiredNeverRevived`):
/// Trace: Grant("a") at t=0 (ttl=1) -> StepClock(1) -> Expire("a") -> ChangeTtl(2).
/// Implementation keeps "a" durably expired and refuses late finish without mutating bytes.
#[test]
fn replay_thread_placement_recompute_ttl() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let short = short_ttl_broker(1_000, false);

    short.apply_at(&path, &reserve_req("a", 10_000, false), 10_000).unwrap();
    let exp = serde_json::to_value(
        short
            .apply_at(&path, &reserve_req_opt_in("a", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(exp["state"], "expired");

    // Raise hold_ttl_ms from 1_000 to 2_000.
    let long = short_ttl_broker(2_000, false);
    let board = long.board(&path, Limit::default(), || Ok(11_000)).unwrap();
    assert!(board.holds.is_empty());
    assert_eq!(board.totals.expired, 1);
    let snap = std::fs::read(&path).unwrap();
    let err = long
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            11_000,
        )
        .unwrap_err();
    assert!(err.message.contains("expired"), "{}", err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap);
}

/// Replay of `ThreadPlacementPrelockClock.cfg` (violates `StaleReportRefused`):
/// Trace: Grant("a") at t=0 (ttl=1) -> StartFinish("a") at t=0 -> StepClock(1) -> CompletePendingFinish(1).
/// Implementation reads clock after BEGIN IMMEDIATE and refuses Finish without mutating bytes.
#[test]
fn replay_thread_placement_prelock_clock() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    broker
        .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
        .unwrap();
    let snap = std::fs::read(&path).unwrap();

    let clock = Arc::new(AtomicU64::new(10_000));
    let mut holder = Connection::open(&path).unwrap();
    let tx = holder
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let (tx_ready, rx_ready) = mpsc::channel();
    let path_t = path.clone();
    let clock_t = Arc::clone(&clock);
    let handle = std::thread::spawn(move || {
        let b = short_ttl_broker(1_000, false);
        tx_ready.send(()).unwrap();
        b.apply_with_clock(
            &path_t,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(1)),
            },
            || Ok(clock_t.load(Ordering::SeqCst)),
        )
    });
    rx_ready.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(40));
    clock.store(11_000, Ordering::SeqCst);
    tx.commit().unwrap();

    let err = handle.join().unwrap().unwrap_err();
    assert!(err.message.contains("expired"), "{}", err.message);
    assert_eq!(std::fs::read(&path).unwrap(), snap);
}

/// Replay of `ThreadPlacementDecreasingFence.cfg` (violates `FenceMonotonic`):
/// Trace: Grant("a") -> Finish("a") -> Grant("b"). Implementation strictly increases fences (1 < 2).
#[test]
fn replay_thread_placement_decreasing_fence() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    let ga = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    let fa = ga["fence"].as_u64().unwrap();
    assert!(fa > 0);
    broker
        .apply_at(
            &path,
            &Request::Finish {
                key: "a".into(),
                child: "child-a".into(),
                fence: Some(Fence(fa)),
            },
            10_000,
        )
        .unwrap();
    let gb = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("b", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    let fb = gb["fence"].as_u64().unwrap();
    assert!(fb > fa, "fence decreased or repeated: {fa} -> {fb}");
}

/// Replay of `ThreadPlacementNoExpiry.cfg` (violates `PastDeadlineReclaimed`):
/// Trace: Grant("a") at t=0 (ttl=1) -> StepClock(1) -> KeepLocal("b").
/// Implementation durably expires "a" in the same write that commits KeepLocal("b").
#[test]
fn replay_thread_placement_no_expiry() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1_000, false);

    broker
        .apply_at(&path, &reserve_req("a", 10_000, false), 10_000)
        .unwrap();
    let kb = serde_json::to_value(
        broker
            .apply_at(&path, &local_reserve_req("b", 11_000, "east"), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(kb["state"], "ran_locally");

    let board = broker.board(&path, Limit::default(), || Ok(11_000)).unwrap();
    assert!(
        board.holds.is_empty(),
        "a remained held past deadline: {:?}",
        board.holds
    );
    assert_eq!(board.totals.expired, 1);
    assert_eq!(board.totals.ran_locally, 1);
}
