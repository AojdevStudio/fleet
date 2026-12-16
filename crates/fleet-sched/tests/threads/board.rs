//! `GET /v1/threads`: the broker's read-only board, through the real service on loopback.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{Command, FLEET, Fleet, Read, STEADY, Stdio, Value, Write, configure};

/// One group of two environments, one slot each.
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

fn broker() -> Fleet {
    let mut fleet = configure(STEADY);
    std::fs::OpenOptions::new()
        .append(true)
        .open(fleet.path("service.toml"))
        .unwrap()
        .write_all(POLICY)
        .unwrap();
    fleet.start_service();
    fleet
}

/// A broker whose store `seed` wrote before the service started.
fn broker_over(seed: &str) -> Fleet {
    let mut fleet = configure(STEADY);
    std::fs::OpenOptions::new()
        .append(true)
        .open(fleet.path("service.toml"))
        .unwrap()
        .write_all(POLICY)
        .unwrap();
    std::fs::create_dir_all(fleet.path("service-data")).unwrap();
    rusqlite::Connection::open(fleet.path("service-data/threads.sqlite3"))
        .unwrap()
        .execute_batch(seed)
        .unwrap();
    fleet.start_service();
    fleet
}

fn now_ms() -> u64 {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

/// `GET /v1/threads{query}` with `auth` as the whole `Authorization` header, or none.
fn read(fleet: &Fleet, query: &str, auth: Option<&str>) -> (u16, Value) {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", fleet.port)).unwrap();
    let auth = auth
        .map(|value| format!("Authorization: {value}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "GET /v1/threads{query} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::String(body.into())))
}

fn board(fleet: &Fleet, query: &str) -> Value {
    let (status, body) = read(fleet, query, Some("Bearer test-token"));
    assert_eq!(status, 200, "{body}");
    body
}

/// Sends one request to the broker through `fleet thread`. Returns whether it succeeded and its
/// output.
fn thread(fleet: &Fleet, body: &Value) -> (bool, Value) {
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
    (out.status.success(), value)
}

fn call(fleet: &Fleet, body: &Value) -> Value {
    let (ok, value) = thread(fleet, body);
    assert!(ok, "{body} failed");
    value
}

fn reserve(fleet: &Fleet, key: &str) -> Value {
    let sample = serde_json::json!({
        "at_ms": now_ms(), "cpu_count": 8, "cpu_used_percent": 10, "available_mb": 8000,
        "healthy": true, "active": 0, "projects": {"example/repo": "remote"}, "models": ["codex/example"]
    });
    let reply = call(
        fleet,
        &serde_json::json!({"op": "reserve", "key": key, "project": "example/repo",
            "model": "codex/example", "samples": {"east": sample, "west": sample}}),
    );
    // Each decision gets its own millisecond, so newest first has one order.
    std::thread::sleep(Duration::from_millis(5));
    reply
}

fn keys(board: &Value) -> Vec<&str> {
    board["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap())
        .collect()
}

#[test]
fn the_board_needs_the_token_and_a_limit_from_1_to_500() {
    let fleet = broker();
    for auth in [None, Some("Bearer wrong-token"), Some("Basic test-token")] {
        let (status, body) = read(&fleet, "", auth);
        assert_eq!(status, 401, "{auth:?} answered {body}");
    }
    for query in ["?limit=0", "?limit=501", "?limit=-1"] {
        let (status, body) = read(&fleet, query, Some("Bearer test-token"));
        assert_eq!(status, 400, "{query} answered {body}");
    }
    for query in ["", "?limit=1", "?limit=500"] {
        board(&fleet, query);
    }
}

/// The board shows each key as `status` does, holds exactly the held keys, pages the newest
/// first, counts every record whatever the page, and never writes the store.
#[test]
fn the_board_shows_what_the_store_holds_and_never_writes_it() {
    let fleet = broker();
    let store = fleet.path("service-data/threads.sqlite3");
    let empty = board(&fleet, "");
    assert_eq!(empty["requests"], serde_json::json!([]), "{empty}");
    assert_eq!(empty["holds"], serde_json::json!({}), "{empty}");
    assert!(!store.exists(), "a read created the store");
    // A refused first request can leave a store with no tables. That is still no records.
    let (ok, _) = thread(&fleet, &serde_json::json!({"op": "status", "key": "nobody"}));
    assert!(!ok, "a status for an unknown key succeeded");
    assert_eq!(board(&fleet, "")["requests"], serde_json::json!([]));

    assert_eq!(reserve(&fleet, "k1")["state"], "launch");
    assert_eq!(reserve(&fleet, "k2")["state"], "launch");
    assert_eq!(reserve(&fleet, "k3")["state"], "waiting");
    call(
        &fleet,
        &serde_json::json!({"op": "finish", "key": "k1", "child": "child-1"}),
    );
    let k2 = call(&fleet, &serde_json::json!({"op": "status", "key": "k2"}));
    call(
        &fleet,
        &serde_json::json!({"op": "not_started", "key": "k2", "environment": k2["environment"]}),
    );
    assert_eq!(reserve(&fleet, "k4")["state"], "launch");

    let before = std::fs::read(&store).unwrap();
    let full = board(&fleet, "");
    assert_eq!(std::fs::read(&store).unwrap(), before, "a read changed the store");
    assert_eq!(full["policy"]["hosts"]["rack"]["limit"], 2, "{full}");
    assert_eq!(keys(&full), ["k4", "k3", "k2", "k1"], "{full}");
    let expected = [
        ("k4", "held"),
        ("k3", "waiting"),
        ("k2", "withdrawn"),
        ("k1", "finished"),
    ];
    let mut holds = serde_json::Map::new();
    for (request, (key, state)) in full["requests"].as_array().unwrap().iter().zip(expected) {
        assert_eq!(request["state"], state, "{request}");
        let status = call(&fleet, &serde_json::json!({"op": "status", "key": key}));
        let evidence = &status["evidence"];
        assert_eq!(request["decided_ms"], evidence["now"], "{key}");
        assert_eq!(request["verdicts"], evidence["decision"]["verdicts"], "{key}");
        assert_eq!(request["project"], "example/repo");
        assert_eq!(request["model"], "codex/example");
        let granted = evidence["decision"]["target"]["environmentId"].clone();
        assert_eq!(request["environment"], granted, "{key}");
        if state == "held" {
            holds.insert(key.into(), granted);
        }
    }
    assert_eq!(full["holds"], Value::Object(holds), "{full}");
    assert_eq!(
        full["totals"],
        serde_json::json!({"requests": 4, "waiting": 1, "held": 1, "finished": 1, "withdrawn": 1, "future_dated": 0}),
        "{full}"
    );

    let page = board(&fleet, "?limit=2");
    assert_eq!(keys(&page), ["k4", "k3"]);
    assert_eq!(
        page["totals"], full["totals"],
        "the limit bounds the page, never the totals"
    );
    assert_eq!(
        page["holds"], full["holds"],
        "the limit bounds the page, never the holds"
    );
}

/// Only a store that is confirmed missing from a data folder that is there reads as the first
/// run. A store the broker cannot reach is an error, never an empty board.
#[test]
fn an_unreadable_store_is_an_error_not_an_empty_board() {
    use std::os::unix::fs::PermissionsExt;
    let fleet = broker();
    let data = fleet.path("service-data");
    board(&fleet, "");
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (status, body) = read(&fleet, "", Some("Bearer test-token"));
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_ne!(status, 200, "an unreadable store answered {body}");
    assert!(body.to_string().contains("threads.sqlite3"), "{body}");
}

#[test]
fn a_vanished_data_folder_is_an_error_not_a_first_run() {
    let fleet = broker();
    board(&fleet, "");
    std::fs::rename(fleet.path("service-data"), fleet.path("service-data.moved")).unwrap();
    let (status, body) = read(&fleet, "", Some("Bearer test-token"));
    std::fs::rename(fleet.path("service-data.moved"), fleet.path("service-data")).unwrap();
    assert_ne!(status, 200, "a vanished data folder answered {body}");
}

/// The first thread store had no `withdrawn` table. The broker adds it at its next write, so a
/// read before then has no withdrawn keys.
#[test]
fn a_store_from_before_withdrawals_reads_with_none_withdrawn() {
    let fleet = broker_over(
        r#"CREATE TABLE requests (
            key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
            environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL
        );
        INSERT INTO requests VALUES
            ('old-wait', 'example/repo', 'codex/example', NULL, NULL,
             '{"now": 1000, "decision": {"target": null, "verdicts": {"east": "busy", "west": "busy"}}}'),
            ('old-held', 'example/repo', 'codex/example', 'east', NULL,
             '{"now": 2000, "decision": {"target": null, "verdicts": {"east": {"free": 1}, "west": "busy"}}}');"#,
    );
    let read = board(&fleet, "");
    assert_eq!(keys(&read), ["old-held", "old-wait"], "{read}");
    assert_eq!(read["holds"], serde_json::json!({"old-held": "east"}), "{read}");
    assert_eq!(
        read["totals"],
        serde_json::json!({"requests": 2, "waiting": 1, "held": 1, "finished": 0, "withdrawn": 0, "future_dated": 0}),
        "{read}"
    );
}

/// The broker creates `requests` and `withdrawn` together, and `withdrawn` refers to `requests`.
/// A store with other tables and no `requests` is not one the broker wrote, so it is an error,
/// never an empty board.
#[test]
fn a_store_with_tables_but_no_requests_is_an_error() {
    let fleet = broker_over("CREATE TABLE withdrawn (key TEXT PRIMARY KEY);");
    let (status, body) = read(&fleet, "", Some("Bearer test-token"));
    assert_ne!(status, 200, "a store with no requests table answered {body}");
    assert!(body.to_string().contains("threads.sqlite3"), "{body}");
}

/// `POST /v1/threads` straight to the service. Returns the status, the reply and the time taken.
fn post(fleet: &Fleet, body: &Value) -> (u16, Value, Duration) {
    let started = std::time::Instant::now();
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", fleet.port)).unwrap();
    let body = body.to_string();
    write!(
        stream,
        "POST /v1/threads HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer test-token\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, reply) = answer.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (
        status,
        serde_json::from_str(reply).unwrap_or(Value::Null),
        started.elapsed(),
    )
}

/// A board read holds the store's read lock only while it copies raw columns, so a reserve that
/// arrives while reads run back to back over a large store still commits well inside the three
/// seconds T3 gives it. Run with `--nocapture` to see the times.
#[test]
fn a_reserve_commits_quickly_while_reads_run_over_a_large_store() {
    const RECORDS: u32 = 20_000;
    let fleet = broker();
    assert_eq!(reserve(&fleet, "seed")["state"], "launch");
    rusqlite::Connection::open(fleet.path("service-data/threads.sqlite3"))
        .unwrap()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
             INSERT INTO requests (key,project,model,environment,evidence)
             SELECT printf('bulk-%05d',i),project,model,NULL,evidence FROM n, requests WHERE key='seed'",
            [RECORDS],
        )
        .unwrap();
    let timed_read = || {
        let started = std::time::Instant::now();
        let read = board(&fleet, "");
        (read, started.elapsed())
    };
    let (read, alone) = timed_read();
    assert_eq!(read["totals"]["requests"], RECORDS + 1);
    let ask = |key: &str| {
        let sample = serde_json::json!({
            "at_ms": now_ms(), "cpu_count": 8, "cpu_used_percent": 10, "available_mb": 8000,
            "healthy": true, "active": 0, "projects": {"example/repo": "remote"}, "models": ["codex/example"]
        });
        post(
            &fleet,
            &serde_json::json!({"op": "reserve", "key": key, "project": "example/repo",
                "model": "codex/example", "samples": {"east": sample, "west": sample}}),
        )
    };
    let quiet: Vec<Duration> = (0..5).map(|i| ask(&format!("quiet-{i}")).2).collect();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let (busy, reads) = std::thread::scope(|scope| {
        let readers: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    let mut times = Vec::new();
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        times.push(timed_read().1);
                    }
                    times
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(200));
        // Nothing asserts until the readers stop, so a failure cannot leave them running.
        let busy: Vec<(u16, Value, Duration)> = (0..10).map(|i| ask(&format!("busy-{i}"))).collect();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let reads: Vec<Duration> = readers.into_iter().flat_map(|r| r.join().unwrap()).collect();
        (busy, reads)
    });
    for (status, reply, _) in &busy {
        assert_eq!(*status, 200, "a reserve during reads failed: {reply}");
    }
    let busy: Vec<Duration> = busy.into_iter().map(|(_, _, took)| took).collect();
    let slowest = |times: &[Duration]| times.iter().max().copied().unwrap_or_default();
    eprintln!(
        "{RECORDS} records: one read alone {alone:?}, {} reads during the reserves, slowest read {:?}, \
         reserve alone slowest {:?}, reserve during reads slowest {:?}, all {busy:?}",
        reads.len(),
        slowest(&reads),
        slowest(&quiet),
        slowest(&busy),
    );
    assert!(reads.len() >= 2, "the reads did not overlap the reserves");
    assert!(
        slowest(&busy) < Duration::from_secs(3),
        "a reserve took {:?} while reads ran",
        slowest(&busy)
    );
}
