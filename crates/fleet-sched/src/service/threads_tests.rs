//! The board's read against a real SQLite store in a temporary folder.
use std::cell::Cell;

use rusqlite::ErrorCode;

use super::*;

/// The current schema with one held request.
const STORE: &str = r#"
CREATE TABLE requests (
    key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
    environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL
);
CREATE TABLE withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));
INSERT INTO requests VALUES ('held', 'example/repo', 'codex/example', 'east', NULL,
    '{"now": 1000, "decision": {"target": null, "verdicts": {"east": {"free": 1}}}}');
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
        "INSERT INTO requests VALUES ('broken', 'example/repo', 'codex/example', NULL, NULL, ?1)",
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
            "INSERT INTO requests VALUES (?1, 'example/repo', 'codex/example', NULL, NULL, ?2)",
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
