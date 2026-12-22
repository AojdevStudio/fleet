//! Requests without `local` on stores written by older brokers: they store what those brokers
//! stored, and only a local decision adds the `ran_locally` table.

use super::Value;
use super::local::{broker, call, fixture, reserve, thread};

const FIXTURES: [&str; 2] = ["threads-main.sqlite3", "threads-board.sqlite3"];

fn tables(store: &std::path::Path) -> Vec<String> {
    let db = rusqlite::Connection::open(store).unwrap();
    let mut names = db
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .unwrap();
    names.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// The stored evidence for `key`, as JSON.
fn evidence(store: &std::path::Path, key: &str) -> Value {
    let db = rusqlite::Connection::open(store).unwrap();
    let text: String = db
        .query_row("SELECT evidence FROM requests WHERE key=?1", [key], |r| r.get(0))
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

fn fields(value: &Value) -> Vec<&str> {
    value.as_object().unwrap().keys().map(String::as_str).collect()
}

/// origin/main's broker writes nothing for a retry on a decided key, a status, or a refusal. The
/// new broker must not either: the file stays byte for byte as that broker left it.
#[test]
fn a_plain_request_that_only_reads_leaves_a_legacy_store_as_it_was() {
    for name in FIXTURES {
        let original = std::fs::read(fixture(name)).unwrap();
        let fleet = broker(true, Some(&fixture(name)));
        let store = fleet.path("service-data/threads.sqlite3");
        for key in ["old-held", "old-finished", "old-withdrawn"] {
            reserve(&fleet, key, &serde_json::json!({}));
        }
        for key in ["old-held", "old-finished", "old-withdrawn", "old-waiting"] {
            call(&fleet, &serde_json::json!({"op": "status", "key": key}));
        }
        call(
            &fleet,
            &serde_json::json!({"op": "not_started", "key": "old-withdrawn", "environment": "west"}),
        );
        for refused in [
            serde_json::json!({"op": "finish", "key": "old-waiting", "child": "child-1"}),
            serde_json::json!({"op": "not_started", "key": "old-held", "environment": "west"}),
            serde_json::json!({"op": "status", "key": "nobody"}),
        ] {
            let (ok, value, _) = thread(&fleet, &refused);
            assert!(!ok, "{name} {refused} answered {value}");
        }
        let after = std::fs::read(&store).unwrap();
        assert!(
            after == original,
            "{name} changed from {} to {} bytes, with tables {:?}",
            original.len(),
            after.len(),
            tables(&store)
        );
    }
}

/// A plain reserve that decides stores the record origin/main's broker stores: the same columns,
/// evidence with the same fields as the fixture's own records, the request exactly as sent, and
/// no new table.
#[test]
fn a_plain_reserve_stores_what_older_brokers_stored() {
    for name in FIXTURES {
        let fleet = broker(true, Some(&fixture(name)));
        let store = fleet.path("service-data/threads.sqlite3");
        let old = evidence(&store, "old-held");
        // East is held by `old-held`, so this launches on west, and the next one waits.
        for (key, state) in [("new-launch", "launch"), ("new-wait", "waiting")] {
            let body = super::local::reserve_body(key, &serde_json::json!({}));
            let reply = call(&fleet, &body);
            assert_eq!(reply["state"], state, "{name} {reply}");
            let stored = evidence(&store, key);
            assert_eq!(fields(&stored), fields(&old), "{name} {key}");
            assert_eq!(fields(&stored["request"]), fields(&old["request"]), "{name} {key}");
            assert_eq!(stored["request"], body, "{name} {key}");
            assert_eq!(
                stored["decision"]["target"],
                reply.get("target").cloned().unwrap_or(Value::Null)
            );
            assert_eq!(stored["decision"]["verdicts"], reply["verdicts"], "{name} {key}");
            let db = rusqlite::Connection::open(&store).unwrap();
            let (environment, child): (Option<String>, Option<String>) = db
                .query_row("SELECT environment, child FROM requests WHERE key=?1", [key], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(environment.as_deref(), reply["target"]["environmentId"].as_str());
            assert_eq!(child, None);
        }
        call(
            &fleet,
            &serde_json::json!({"op": "finish", "key": "new-launch", "child": "new-child"}),
        );
        call(
            &fleet,
            &serde_json::json!({"op": "not_started", "key": "old-held", "environment": "east"}),
        );
        assert_eq!(tables(&store), ["broker_clock", "requests", "withdrawn"], "{name}");
    }
}
