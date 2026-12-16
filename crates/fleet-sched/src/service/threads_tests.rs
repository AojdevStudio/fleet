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
