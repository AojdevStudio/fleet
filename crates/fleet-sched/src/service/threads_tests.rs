//! The board's read against a real SQLite store in a temporary folder.
use std::cell::Cell;

use rusqlite::ErrorCode;

use super::*;

/// The current schema with one held request.
const STORE: &str = r#"
CREATE TABLE requests (
    key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
    environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL,
    granted_ms INTEGER, fence INTEGER
);
CREATE TABLE withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));
INSERT INTO requests VALUES ('held', 'example/repo', 'codex/example', 'east', NULL,
    '{"now": 1000, "decision": {"target": null, "verdicts": {"east": {"free": 1}}}}',
    1000, 1);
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
    let (_, rows) = snapshot(&path, || Ok(5000)).unwrap();
    assert_eq!(rows.len(), 1);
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
        .map(|(key, record, decided_ms, verdicts)| {
            [
                Some(key),
                Some(&record.project),
                Some(&record.model),
                record.environment.as_ref(),
                record.child.as_ref(),
                record.ran_locally.as_ref(),
                decided_ms.as_ref(),
                verdicts.as_ref(),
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
    let (_, rows) = snapshot(&path, || Ok(5000)).unwrap();
    assert_eq!(rows.len(), RECORDS + 1);
    let bytes = returned_bytes(&rows);
    assert!(
        bytes < 16 * 1024,
        "the snapshot returned {bytes} bytes for {} records",
        rows.len()
    );
}

#[test]
fn a_hold_past_its_lifetime_no_longer_counts_on_the_board() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    Connection::open(&path).unwrap().execute_batch(STORE).unwrap();
    // STORE holds `held` granted at t=1000. Two hours later it must no longer hold a slot.
    let board = broker()
        .board(&path, Limit::default(), || Ok(1000 + 2 * 60 * 60 * 1000))
        .unwrap();
    assert!(
        board.holds.is_empty(),
        "expired hold still counted against capacity: {:?}",
        board.holds
    );
    assert_eq!(board.totals.held, 0);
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
    }
}

/// C1 & C2: A granted hold records `granted_ms` and a monotonic `fence`; past `hold_ttl_ms` it no
/// longer counts against capacity, stays expired across restarts, and lets another key claim the slot.
#[test]
fn hold_records_grant_time_and_fence_and_expires_idempotently() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("threads.sqlite3");
    let broker = short_ttl_broker(1000, false);

    // Grant k1 at t=10_000 -> fence 1, granted_ms 10_000.
    let g1 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k1", 10_000, false), 10_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g1["state"], "launch");
    assert_eq!(g1["fence"], 1);
    let db = Connection::open(&path).unwrap();
    let (granted, fence): (Option<i64>, Option<i64>) = db
        .query_row("SELECT granted_ms, fence FROM requests WHERE key='k1'", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((granted, fence), (Some(10_000), Some(1)));
    drop(db);

    // Before expiry (t=10_999), k1 still holds east so k2 waits.
    let w2 = serde_json::to_value(
        broker
            .apply_at(&path, &reserve_req("k2", 10_999, false), 10_999)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(w2["state"], "waiting");

    // At expiry (t=11_000), k1 no longer counts against capacity; board shows expired, not held.
    let board_before = broker.board(&path, Limit::default(), || Ok(11_000)).unwrap();
    assert!(board_before.holds.is_empty());
    assert_eq!(board_before.totals.held, 0);
    assert_eq!(board_before.totals.expired, 1);

    // k2 now claims east with fence 2; k1 stays expired and is never revived.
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
            .apply_at(&path, &reserve_req("k1", 11_000, false), 11_000)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(k1_again["state"], "expired");
    assert_eq!(k1_again["fence"], 1);

    // Restart / re-read at the same time reproduces the exact same live holds and totals.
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
        let (old_granted, old_fence): (Option<i64>, Option<i64>) = db
            .query_row("SELECT granted_ms, fence FROM requests WHERE key='old-held'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(
            (old_granted, old_fence),
            (Some(i64::try_from(migration_now).unwrap()), Some(1)),
            "{name}"
        );
        let (new_granted, new_fence): (Option<i64>, Option<i64>) = db
            .query_row("SELECT granted_ms, fence FROM requests WHERE key='new-key'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(
            (new_granted, new_fence),
            (Some(i64::try_from(migration_now).unwrap()), Some(2)),
            "{name}"
        );
        drop(db);

        // Just before TTL ends, both holds are live.
        let mid = broker
            .board(&copy, Limit::default(), || Ok(migration_now + 4_999))
            .unwrap();
        assert_eq!(mid.totals.held, 2, "{name}");
        assert_eq!(mid.totals.expired, 0, "{name}");

        // Once TTL elapses after migration_now, both holds expire and a new reserve claims east with fence 3.
        let after = broker
            .board(&copy, Limit::default(), || Ok(migration_now + 5_000))
            .unwrap();
        assert!(after.holds.is_empty(), "{name} {:?}", after.holds);
        assert_eq!(after.totals.held, 0, "{name}");
        assert_eq!(after.totals.expired, 2, "{name}");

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
    }
}
