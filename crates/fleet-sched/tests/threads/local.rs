//! `reserve` with `"local"`: the broker leaves work it would not place elsewhere to the caller's
//! own machine, through the real service on loopback.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{Command, FLEET, Fleet, Read, STEADY, Stdio, Value, Write, configure};

/// One rack with two environments, one slot each.
const POLICY: &[u8] = br#"
[threads]
cores_per_thread = 1
mb_per_thread = 1000
[threads.hosts.rack]
limit = 2
[threads.hosts.rack.environments.east]
limit = 1
protect_cores = 0
protect_mb = 0
projects = ["example/repo"]
[threads.hosts.rack.environments.west]
limit = 1
protect_cores = 0
protect_mb = 0
projects = ["example/repo"]
"#;

/// A broker with thread routing on, or off, over the store file `store` when one is given.
pub(super) fn broker(routing: bool, store: Option<&Path>) -> Fleet {
    let mut fleet = configure(STEADY);
    if routing {
        std::fs::OpenOptions::new()
            .append(true)
            .open(fleet.path("service.toml"))
            .unwrap()
            .write_all(POLICY)
            .unwrap();
    }
    if let Some(store) = store {
        std::fs::create_dir_all(fleet.path("service-data")).unwrap();
        std::fs::copy(store, fleet.path("service-data/threads.sqlite3")).unwrap();
    }
    fleet.start_service();
    fleet
}

pub(super) fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// Sends one request through `fleet thread`. Returns whether it succeeded, its output and its
/// error text.
pub(super) fn thread(fleet: &Fleet, body: &Value) -> (bool, Value, String) {
    let mut child = Command::new(FLEET)
        .args(["thread", "--server", &fleet.server(), "--token-file"])
        .arg(fleet.path("token"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), body).unwrap();
    let out = child.wait_with_output().unwrap();
    let value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    (
        out.status.success(),
        value,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

pub(super) fn call(fleet: &Fleet, body: &Value) -> Value {
    let (ok, value, error) = thread(fleet, body);
    assert!(ok, "{body} failed: {error}");
    value
}

/// A reserve with fresh samples for both environments, and `extra` merged into the request.
pub(super) fn reserve_body(key: &str, extra: &Value) -> Value {
    let sample = serde_json::json!({
        "at_ms": now_ms(), "cpu_count": 8, "cpu_used_percent": 10, "available_mb": 8000,
        "healthy": true, "active": 0, "projects": {"example/repo": "remote"}, "models": ["codex/example"]
    });
    let mut body = serde_json::json!({"op": "reserve", "key": key, "project": "example/repo",
        "model": "codex/example", "samples": {"east": sample, "west": sample}});
    for (field, value) in extra.as_object().unwrap() {
        body[field] = value.clone();
    }
    body
}

pub(super) fn reserve(fleet: &Fleet, key: &str, extra: &Value) -> Value {
    let reply = call(fleet, &reserve_body(key, extra));
    // Each decision gets its own millisecond, so newest first has one order.
    std::thread::sleep(Duration::from_millis(5));
    reply
}

fn board(fleet: &Fleet) -> Value {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", fleet.port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    write!(
        stream,
        "GET /v1/threads HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer test-token\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{answer}");
    serde_json::from_str(body).unwrap()
}

/// The board's row for `key`.
fn row<'a>(board: &'a Value, key: &str) -> &'a Value {
    board["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == key)
        .unwrap_or_else(|| panic!("{key} is not on the board {board}"))
}

/// A key left to its caller answers `ran_locally` with its environment, holds nothing, refuses
/// `finish` and `not_started`, and stays that way across a restart. The board shows it.
#[test]
fn a_local_reserve_runs_locally_or_launches_and_never_waits() {
    let mut fleet = broker(true, None);
    let store = fleet.path("service-data/threads.sqlite3");
    let laptop = serde_json::json!({"local": "laptop"});
    let west = serde_json::json!({"local": "west"});

    // Both slots free: Fleet's choice is east, which is not the caller's, so it launches there.
    let first = reserve(&fleet, "first", &laptop);
    assert_eq!(first["state"], "launch", "{first}");
    assert_eq!(first["target"]["environmentId"], "east", "{first}");
    // Fleet's choice is now west, the caller's own environment, so the work stays there.
    let own = reserve(&fleet, "own", &west);
    assert_eq!(
        own,
        serde_json::json!({"key": "own", "state": "ran_locally", "environment": "west"})
    );
    // `own` held nothing, so west is still free for a plain request.
    let plain = reserve(&fleet, "plain", &serde_json::json!({}));
    assert_eq!(plain["target"]["environmentId"], "west", "{plain}");
    // No machine qualifies: a plain request waits, a local one runs on its own machine.
    assert_eq!(
        reserve(&fleet, "plain-full", &serde_json::json!({}))["state"],
        "waiting"
    );
    let full = reserve(&fleet, "full", &laptop);
    assert_eq!(
        full,
        serde_json::json!({"key": "full", "state": "ran_locally", "environment": "laptop"})
    );

    for restart in [false, true] {
        if restart {
            fleet.stop_service();
            fleet.start_service();
        }
        for extra in [&laptop, &west, &serde_json::json!({})] {
            let again = call(&fleet, &reserve_body("own", extra));
            assert_eq!(
                again,
                serde_json::json!({"key": "own", "state": "ran_locally", "environment": "west"}),
                "restart {restart}"
            );
        }
        let status = call(&fleet, &serde_json::json!({"op": "status", "key": "own"}));
        assert_eq!(status["state"], "ran_locally", "{status}");
        assert_eq!(status["environment"], "west", "{status}");
        assert_eq!(status["evidence"]["request"]["local"], "west", "{status}");
        assert_eq!(
            status["evidence"]["decision"]["target"]["environmentId"], "west",
            "{status}"
        );
        let before = std::fs::read(&store).unwrap();
        for refused in [
            serde_json::json!({"op": "finish", "key": "own", "child": "child-1"}),
            serde_json::json!({"op": "not_started", "key": "own", "environment": "west"}),
        ] {
            let (ok, _, error) = thread(&fleet, &refused);
            assert!(!ok, "{refused} succeeded");
            assert!(error.contains("left to its own machine"), "{error}");
        }
        assert_eq!(std::fs::read(&store).unwrap(), before, "a refusal changed the store");

        let shown = board(&fleet);
        assert_eq!(
            shown["holds"],
            serde_json::json!({"first": "east", "plain": "west"}),
            "{shown}"
        );
        assert_eq!(
            shown["totals"],
            serde_json::json!({"requests": 5, "waiting": 1, "held": 2, "expired": 0, "finished": 0, "withdrawn": 0,
                "ran_locally": 2, "future_dated": 0}),
            "{shown}"
        );
        for (key, environment) in [("own", "west"), ("full", "laptop")] {
            assert_eq!(row(&shown, key)["state"], "ran_locally", "{shown}");
            assert_eq!(row(&shown, key)["environment"], environment, "{shown}");
        }
    }
}

/// Every refusal comes before any write: the store file is byte for byte what it was.
#[test]
fn a_refused_local_reserve_leaves_the_store_as_it_was() {
    let fleet = broker(true, None);
    let store = fleet.path("service-data/threads.sqlite3");
    reserve(&fleet, "known", &serde_json::json!({"local": "laptop"}));
    reserve(&fleet, "kept", &serde_json::json!({"local": "west"}));
    let before = std::fs::read(&store).unwrap();
    let mut other_project = reserve_body("known", &serde_json::json!({"local": "laptop"}));
    other_project["project"] = "example/other".into();
    let mut other_model = reserve_body("kept", &serde_json::json!({"local": "west"}));
    other_model["model"] = "codex/other".into();
    let refusals = [
        reserve_body("new", &serde_json::json!({"local": "laptop", "extra": true})),
        other_project,
        other_model,
        reserve_body(" new", &serde_json::json!({"local": "laptop"})),
        reserve_body("new", &serde_json::json!({"local": ""})),
        reserve_body("new", &serde_json::json!({"local": " laptop"})),
        reserve_body("new", &serde_json::json!({"local": 7})),
        reserve_body("new", &serde_json::json!({"local": null})),
        reserve_body("known", &serde_json::json!({"local": null})),
        reserve_body("new", &serde_json::json!({"local": "laptop", "model": "no-provider"})),
    ];
    for body in &refusals {
        let (ok, value, _) = thread(&fleet, body);
        assert!(!ok, "{body} answered {value}");
        assert_eq!(std::fs::read(&store).unwrap(), before, "{body} changed the store");
    }
}

/// With thread routing off, a local reserve is refused and an existing store is not touched.
#[test]
fn a_local_reserve_with_routing_off_leaves_the_store_as_it_was() {
    let fixture = fixture("threads-board.sqlite3");
    let fleet = broker(false, Some(&fixture));
    let (ok, value, error) = thread(&fleet, &reserve_body("new", &serde_json::json!({"local": "laptop"})));
    assert!(!ok, "{value}");
    assert!(error.contains("Thread routing is disabled."), "{error}");
    assert_eq!(
        std::fs::read(fleet.path("service-data/threads.sqlite3")).unwrap(),
        std::fs::read(&fixture).unwrap()
    );
}

/// Stores written by origin/main (1916708) and by the board branch (48048fb) read and write with
/// no migration. Each fixture holds `old-finished` on east, `old-withdrawn` from west,
/// `old-waiting` and `old-held` on east, made by that version's own broker.
#[test]
fn stores_from_older_brokers_read_and_write() {
    for name in ["threads-main.sqlite3", "threads-board.sqlite3"] {
        let mut fleet = broker(true, Some(&fixture(name)));
        let tables = |fleet: &Fleet| -> Vec<String> {
            let db = rusqlite::Connection::open(fleet.path("service-data/threads.sqlite3")).unwrap();
            let mut names = db
                .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
                .unwrap();
            names.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
        };
        // The board reads a store with no `ran_locally` table as having no such key.
        assert_eq!(tables(&fleet), ["requests", "withdrawn"], "{name}");
        let before = board(&fleet);
        assert_eq!(
            before["holds"],
            serde_json::json!({"old-held": "east"}),
            "{name} {before}"
        );
        assert_eq!(
            before["totals"],
            serde_json::json!({"requests": 4, "waiting": 1, "held": 1, "expired": 0, "finished": 1, "withdrawn": 1,
                "ran_locally": 0, "future_dated": 0}),
            "{name} {before}"
        );
        for (key, state) in [
            ("old-finished", "finished"),
            ("old-withdrawn", "withdrawn"),
            ("old-held", "held"),
        ] {
            let status = call(&fleet, &serde_json::json!({"op": "status", "key": key}));
            assert_eq!(status["state"], state, "{name} {status}");
            assert_eq!(row(&before, key)["state"], state, "{name} {before}");
        }
        assert_eq!(reserve(&fleet, "old-held", &serde_json::json!({}))["state"], "held");
        // East is held, so Fleet's choice is west.
        let own = reserve(&fleet, "new-own", &serde_json::json!({"local": "west"}));
        assert_eq!(own["state"], "ran_locally", "{name} {own}");
        let elsewhere = reserve(&fleet, "old-waiting", &serde_json::json!({"local": "laptop"}));
        assert_eq!(elsewhere["target"]["environmentId"], "west", "{name} {elsewhere}");
        assert_eq!(reserve(&fleet, "new-plain", &serde_json::json!({}))["state"], "waiting");
        assert_eq!(
            tables(&fleet),
            ["broker_clock", "ran_locally", "requests", "withdrawn"],
            "{name}"
        );
        fleet.stop_service();
        fleet.start_service();
        let after = board(&fleet);
        assert_eq!(
            after["totals"],
            serde_json::json!({"requests": 6, "waiting": 1, "held": 2, "expired": 0, "finished": 1, "withdrawn": 1,
                "ran_locally": 1, "future_dated": 0}),
            "{name} {after}"
        );
        assert_eq!(row(&after, "new-own")["environment"], "west", "{name} {after}");
        assert_eq!(
            call(&fleet, &serde_json::json!({"op": "status", "key": "new-own"}))["state"],
            "ran_locally"
        );
    }
}
