#![expect(clippy::unwrap_used, reason = "tests fail at the assertion site")]
//! The broker read through the real engine and fake brokers on loopback, with temporary files and
//! fictional names. Nothing here contacts a real machine or the live broker.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use fleet::broker::view::{BoardRead, BrokerView};
use fleet::engine::{Engine, MemorySecrets};
use futures::StreamExt;
use serde_json::json;
use tokio::sync::{Notify, mpsc};

const TOKEN: &str = "fictional-tokens";

/// A board as the broker writes it, told apart by its `now_ms`.
fn board(id: u64) -> serde_json::Value {
    json!({
        "now_ms": id,
        "policy": { "cores_per_thread": 1, "mb_per_thread": 1000, "hosts": {
            "rack": { "limit": 2, "environments": { "env-box": { "limit": 2, "protect_cores": 0, "protect_mb": 0, "projects": ["example/repo"] } } }
        } },
        "holds": { "k1": "env-box" },
        "totals": { "requests": 1, "waiting": 0, "held": 1, "finished": 0, "withdrawn": 0, "ran_locally": 0, "future_dated": 0 },
        "requests": [{ "key": "k1", "project": "example/repo", "model": "demo/model", "state": "held",
            "environment": "env-box", "decided_ms": id, "verdicts": { "env-box": { "free": 2 } } }],
    })
}

/// Every reply closes its connection, so a stopped fake refuses the next read.
fn reply(status: StatusCode, body: String) -> Response {
    (status, [("connection", "close")], body).into_response()
}

struct Setup {
    _dir: tempfile::TempDir,
    engine: Arc<Engine>,
    token: String,
}

/// An engine with a temporary config, a missing inventory and a token file holding [`TOKEN`].
fn setup() -> Setup {
    loaded(None)
}

/// An engine loaded from a settings file that already names `address`, as after a restart. No
/// save ran, so no wake is stored.
fn loaded(address: Option<&str>) -> Setup {
    loaded_with(address, |engine| engine)
}

/// [`loaded`], with `configure` applied to the engine before it is shared.
fn loaded_with(address: Option<&str>, configure: impl FnOnce(Engine) -> Engine) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, format!("{TOKEN}\n")).unwrap();
    let token = token.display().to_string();
    let broker = address.map(|address| json!({ "address": address, "tokenFile": token }));
    let config = json!({ "inventoryPath": dir.path().join("missing.toml"), "broker": broker });
    std::fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
    let engine = Engine::load(dir.path().join("config.json"), Arc::new(MemorySecrets::default())).unwrap();
    Setup {
        engine: Arc::new(configure(engine)),
        token,
        _dir: dir,
    }
}

fn broker(engine: &Engine) -> BrokerView {
    engine.view().broker
}

fn current(engine: &Engine) -> (String, BoardRead) {
    match broker(engine) {
        BrokerView::Current { address, read } => (address, read),
        other => panic!("not a current board: {other:?}"),
    }
}

/// A fake broker that counts its requests and records each one's bearer header.
#[derive(Clone, Default)]
struct Seen {
    authorizations: Arc<Mutex<Vec<Option<String>>>>,
}

impl Seen {
    fn record(&self, headers: &HeaderMap) {
        let header = headers.get("authorization").map(|v| v.to_str().unwrap().to_owned());
        self.authorizations.lock().unwrap().push(header);
    }

    fn count(&self) -> usize {
        self.authorizations.lock().unwrap().len()
    }
}

#[tokio::test]
async fn a_redirect_is_never_followed_and_no_second_request_carries_the_token() {
    let (first, elsewhere) = (Seen::default(), Seen::default());
    let seen = elsewhere.clone();
    let other = common::serve(Router::new().fallback(move |headers: HeaderMap| {
        let seen = seen.clone();
        async move {
            seen.record(&headers);
            reply(StatusCode::OK, board(2).to_string())
        }
    }))
    .await;
    let (seen, location) = (first.clone(), format!("{other}/v1/threads"));
    let address = common::serve(Router::new().fallback(move |headers: HeaderMap| {
        let (seen, location) = (seen.clone(), location.clone());
        async move {
            seen.record(&headers);
            let mut response = reply(StatusCode::TEMPORARY_REDIRECT, String::new());
            response.headers_mut().insert("location", location.parse().unwrap());
            response
        }
    }))
    .await;
    let s = setup();
    s.engine.set_broker(&address, &s.token).unwrap();
    s.engine.poll_broker().await;
    assert_eq!(first.count(), 1);
    assert_eq!(elsewhere.count(), 0, "the redirect was followed");
    let BrokerView::Failed { error, last, .. } = broker(&s.engine) else {
        panic!("a redirect is not a board: {:?}", broker(&s.engine));
    };
    assert_eq!(error, "The Fleet service answered HTTP 307.");
    assert_eq!(last, None);
}

#[tokio::test]
async fn a_401_a_500_and_a_closed_port_each_keep_the_last_good_board_with_its_read_time() {
    // 0 answers the board, 1 answers 500, and any other request is checked against the token.
    let mode = Arc::new(AtomicUsize::new(0));
    let switch = mode.clone();
    let app = Router::new().route(
        "/v1/threads",
        get(move |headers: HeaderMap| {
            let mode = switch.clone();
            async move {
                let bearer = headers.get("authorization").unwrap().to_str().unwrap().to_owned();
                if bearer != format!("Bearer {TOKEN}") {
                    return reply(StatusCode::UNAUTHORIZED, "{\"error\":\"no\"}".into());
                }
                match mode.load(Ordering::SeqCst) {
                    0 => reply(StatusCode::OK, board(1).to_string()),
                    _ => reply(StatusCode::INTERNAL_SERVER_ERROR, "{\"error\":\"locked\"}".into()),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move { stopped.await.unwrap() })
            .await
            .unwrap();
    });
    let s = setup();
    s.engine.set_broker(&address, &s.token).unwrap();
    assert_eq!(
        broker(&s.engine),
        BrokerView::Checking {
            address: address.clone()
        }
    );
    s.engine.poll_broker().await;
    let (_, first) = current(&s.engine);
    assert_eq!(first.board.now_ms, 1);

    let failed = |engine: &Engine| match broker(engine) {
        BrokerView::Failed {
            address: at,
            error,
            failed_at,
            last,
        } => {
            assert_eq!(at, address);
            let last = last.unwrap();
            assert_eq!(last, first, "the old board keeps the time it was read");
            assert!(failed_at >= last.read_at);
            error
        }
        other => panic!("a failed read is not current: {other:?}"),
    };
    mode.store(1, Ordering::SeqCst);
    s.engine.poll_broker().await;
    assert_eq!(failed(&s.engine), "The Fleet service answered HTTP 500.");

    std::fs::write(&s.token, "fictional-wrong-token\n").unwrap();
    s.engine.poll_broker().await;
    assert_eq!(failed(&s.engine), "The Fleet service answered HTTP 401.");

    stop.send(()).unwrap();
    server.await.unwrap();
    s.engine.poll_broker().await;
    assert_eq!(
        failed(&s.engine),
        format!("Couldn't connect to the Fleet service at {address}.")
    );
}

#[tokio::test]
async fn each_token_file_problem_has_its_own_sentence_and_sends_nothing() {
    let seen = Seen::default();
    let counter = seen.clone();
    let address = common::serve(Router::new().fallback(move |headers: HeaderMap| {
        let counter = counter.clone();
        async move {
            counter.record(&headers);
            reply(StatusCode::OK, board(1).to_string())
        }
    }))
    .await;
    let s = setup();
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).display().to_string();
    let locked = path("locked");
    std::fs::write(&locked, TOKEN).unwrap();
    std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
    for (name, contents) in [
        ("empty", b" \n\t\n".as_slice()),
        ("broken", b"fictional\ntoken".as_slice()),
        ("control", b"fictional\x7ftoken".as_slice()),
        ("binary", b"fictional\xfftoken".as_slice()),
    ] {
        std::fs::write(path(name), contents).unwrap();
    }
    let cases = [
        (
            path("missing"),
            format!("The Fleet token file {} doesn't exist.", path("missing")),
        ),
        (
            path("empty"),
            format!(
                "The Fleet token file {} holds no token once the white space around it is removed.",
                path("empty")
            ),
        ),
        (
            path("broken"),
            format!(
                "The Fleet token file {} holds a character an HTTP header can't carry, such as a line break.",
                path("broken")
            ),
        ),
        (
            path("control"),
            format!(
                "The Fleet token file {} holds a character an HTTP header can't carry, such as a line break.",
                path("control")
            ),
        ),
        (
            path("binary"),
            format!("The Fleet token file {} is not valid UTF-8 text.", path("binary")),
        ),
        (
            dir.path().display().to_string(),
            format!("The Fleet token file {} is not a regular file.", dir.path().display()),
        ),
        (locked.clone(), format!("Couldn't read the Fleet token file {locked}: ")),
    ];
    for (file, sentence) in cases {
        s.engine.set_broker(&address, &file).unwrap();
        s.engine.poll_broker().await;
        let BrokerView::Failed { error, last, .. } = broker(&s.engine) else {
            panic!("{file}: no board without a token: {:?}", broker(&s.engine));
        };
        assert!(error.starts_with(&sentence), "{file}: {error}");
        assert_eq!(last, None);
    }
    assert_eq!(seen.count(), 0, "a read with no usable token sent a request");
}

/// A fake broker whose first request waits until `release`, then answers board 1. Later requests
/// answer board 2 at once. Each request's arrival is sent on the returned channel.
async fn slow_then_fast(release: Arc<Notify>) -> (String, mpsc::UnboundedReceiver<usize>) {
    let (arrived, arrivals) = mpsc::unbounded_channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let address = common::serve(Router::new().fallback(move || {
        let (arrived, release, calls) = (arrived.clone(), release.clone(), calls.clone());
        async move {
            let call = calls.fetch_add(1, Ordering::SeqCst);
            arrived.send(call).unwrap();
            if call == 0 {
                release.notified().await;
                return reply(StatusCode::OK, board(1).to_string());
            }
            reply(StatusCode::OK, board(2).to_string())
        }
    }))
    .await;
    (address, arrivals)
}

/// A fake broker that answers `id`'s board at once and sends each arrival on the channel. A
/// request that is not `GET /v1/threads?limit=50` gets no answer and sends no arrival.
async fn fast(id: u64) -> (String, mpsc::UnboundedReceiver<usize>) {
    let (arrived, arrivals) = mpsc::unbounded_channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let address = common::serve(
        Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri| {
            let (arrived, calls) = (arrived.clone(), calls.clone());
            async move {
                assert_eq!(
                    (method, uri.to_string()),
                    (axum::http::Method::GET, "/v1/threads?limit=50".to_owned())
                );
                arrived.send(calls.fetch_add(1, Ordering::SeqCst)).unwrap();
                reply(StatusCode::OK, board(id).to_string())
            }
        }),
    )
    .await;
    (address, arrivals)
}

/// A save during a slow read: the old read never lands under the new setting, whether it finishes
/// before or after the new setting's own read.
#[tokio::test]
async fn a_read_started_before_a_save_never_lands_under_the_new_setting() {
    for new_read_first in [false, true] {
        let release = Arc::new(Notify::new());
        let (slow, mut arrivals) = slow_then_fast(release.clone()).await;
        let (other, _other_arrivals) = fast(3).await;
        let s = setup();
        s.engine.set_broker(&slow, &s.token).unwrap();
        let polling = s.engine.clone();
        let old = tokio::spawn(async move { polling.poll_broker().await });
        arrivals.recv().await.unwrap();
        s.engine.set_broker(&other, &s.token).unwrap();
        if new_read_first {
            s.engine.poll_broker().await;
            release.notify_one();
            old.await.unwrap();
        } else {
            release.notify_one();
            old.await.unwrap();
            assert_eq!(broker(&s.engine), BrokerView::Checking { address: other.clone() });
            s.engine.poll_broker().await;
        }
        let (address, read) = current(&s.engine);
        assert_eq!(
            (address, read.board.now_ms),
            (other, 3),
            "new read first: {new_read_first}"
        );
    }
}

/// Runs the engine's poll loop with an interval no test waits for, so only a wake starts a read.
fn spawn_loop(engine: &Arc<Engine>, after_read: impl FnMut() + Send + 'static) -> tokio::task::JoinHandle<()> {
    let engine = engine.clone();
    tokio::spawn(async move { engine.poll_broker_loop(Duration::from_secs(3600), after_read).await })
}

/// How long a wake may take before the test calls it lost. Only a failure waits this long.
const LOST: Duration = Duration::from_secs(10);

#[tokio::test]
async fn a_save_during_a_read_starts_a_read_when_it_ends() {
    let release = Arc::new(Notify::new());
    let (slow, mut slow_arrivals) = slow_then_fast(release.clone()).await;
    let (other, mut other_arrivals) = fast(3).await;
    let s = loaded(Some(&slow));
    let running = spawn_loop(&s.engine, || {});
    slow_arrivals.recv().await.unwrap();
    s.engine.set_broker(&other, &s.token).unwrap();
    release.notify_one();
    tokio::time::timeout(LOST, other_arrivals.recv())
        .await
        .expect("the save's wake was lost")
        .unwrap();
    running.abort();
}

#[tokio::test]
async fn a_save_right_after_a_read_finishes_starts_a_read_at_once() {
    let (first, _first_arrivals) = fast(1).await;
    let (other, mut other_arrivals) = fast(3).await;
    let s = loaded(Some(&first));
    // The hook runs after the first read lands and before the loop waits: the window to prove.
    let (engine, token, mut saved) = (s.engine.clone(), s.token.clone(), false);
    let running = spawn_loop(&s.engine, move || {
        if !saved {
            saved = true;
            engine.set_broker(&other, &token).unwrap();
        }
    });
    tokio::time::timeout(LOST, other_arrivals.recv())
        .await
        .expect("the save's wake was lost")
        .unwrap();
    running.abort();
}

/// Refresh Now during a read: the loop reads again when that read ends, not after the interval.
#[tokio::test]
async fn a_refresh_during_a_read_starts_a_read_when_it_ends() {
    let release = Arc::new(Notify::new());
    let (slow, mut arrivals) = slow_then_fast(release.clone()).await;
    let s = loaded(Some(&slow));
    let running = spawn_loop(&s.engine, || {});
    assert_eq!(arrivals.recv().await.unwrap(), 0);
    s.engine.refresh_broker();
    release.notify_one();
    let next = tokio::time::timeout(LOST, arrivals.recv()).await;
    assert_eq!(next.expect("the refresh was lost").unwrap(), 1);
    running.abort();
}

/// Fails the test after freeing a read stuck on `fifo`, so the runtime can shut down.
fn fail_after_freeing(fifo: &std::path::Path, message: String) -> ! {
    let fifo = fifo.to_owned();
    std::thread::spawn(move || drop(std::fs::OpenOptions::new().write(true).open(fifo)));
    panic!("{message}");
}

/// A token file that is a named pipe gets its own sentence and does not hold the poll loop: after
/// a later save of a regular token file, the fake broker receives a request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_named_pipe_as_token_file_has_its_sentence_and_frees_the_poll() {
    let (good, mut arrivals) = fast(1).await;
    let s = loaded(None);
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("pipe");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let (finished, mut reads) = mpsc::unbounded_channel();
    let running = spawn_loop(&s.engine, move || finished.send(()).unwrap());
    s.engine.set_broker(&good, &fifo.display().to_string()).unwrap();
    // Longer than the read deadline, so a read the deadline ends still reports here.
    if tokio::time::timeout(Duration::from_secs(20), reads.recv())
        .await
        .is_err()
    {
        fail_after_freeing(&fifo, "the read never finished".into());
    }
    let expected = format!("The Fleet token file {} is not a regular file.", fifo.display());
    match broker(&s.engine) {
        BrokerView::Failed { error, .. } if error == expected => {}
        other => fail_after_freeing(&fifo, format!("{other:?}")),
    }
    s.engine.set_broker(&good, &s.token).unwrap();
    tokio::time::timeout(LOST, arrivals.recv())
        .await
        .expect("the later setting was not read")
        .unwrap();
    running.abort();
}

/// Refresh Now in the instant after a read finishes, before the loop waits: the next read starts
/// without the interval.
#[tokio::test]
async fn a_refresh_right_after_a_read_finishes_starts_a_read_at_once() {
    let (address, mut arrivals) = fast(1).await;
    let s = loaded(Some(&address));
    let (engine, mut refreshed) = (s.engine.clone(), false);
    let running = spawn_loop(&s.engine, move || {
        if !refreshed {
            refreshed = true;
            engine.refresh_broker();
        }
    });
    // The fake sends no arrival for a request it refuses, so this wait needs its own deadline.
    let first = tokio::time::timeout(LOST, arrivals.recv()).await;
    assert_eq!(first.expect("the first read never reached the broker").unwrap(), 0);
    let next = tokio::time::timeout(LOST, arrivals.recv()).await;
    assert_eq!(next.expect("the refresh was lost").unwrap(), 1);
    running.abort();
}

/// With demo data the poll loop starts no read, even with an address saved.
#[test]
fn demo_data_starts_no_broker_read() {
    let s = loaded(Some("http://127.0.0.1:9"));
    assert!(s.engine.reads_broker());
    s.engine.set_demo_mode(true).unwrap();
    assert!(!s.engine.reads_broker());
}

/// A fake broker that reads one request on each connection, writes `answer` as the whole reply and
/// closes the connection. It can send what no HTTP server library sends: a bad header, or a body
/// shorter than its length.
async fn raw(answer: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = [0; 4096];
                // A client that hangs up early is the case under test, so neither result matters.
                drop(socket.read(&mut request).await);
                drop(socket.write_all(answer.as_bytes()).await);
            });
        }
    });
    format!("http://{address}")
}

/// A fake broker that reads one request on each connection, writes `answer`, then holds the
/// connection open without sending more.
async fn stalled(answer: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = [0; 4096];
                drop(socket.read(&mut request).await);
                drop(socket.write_all(answer.as_bytes()).await);
                tokio::time::sleep(Duration::from_secs(60)).await;
                drop(socket);
            });
        }
    });
    format!("http://{address}")
}

/// A service that stalls before its headers and one that stalls inside its body each get a
/// sentence true for that stall. Both reads run at once, so the test waits the 10 second limit once.
#[tokio::test]
async fn a_stall_before_the_headers_and_a_stall_in_the_body_have_their_own_sentences() {
    let silent = stalled("").await;
    let partial = stalled("HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"now_ms\"").await;
    let (a, b) = (setup(), setup());
    a.engine.set_broker(&silent, &a.token).unwrap();
    b.engine.set_broker(&partial, &b.token).unwrap();
    tokio::join!(a.engine.poll_broker(), b.engine.poll_broker());
    for (s, sentence) in [
        (
            &a,
            format!("The reply headers from the Fleet service at {silent} didn't arrive within 10 seconds."),
        ),
        (
            &b,
            format!("The reply from the Fleet service at {partial} didn't finish within 10 seconds."),
        ),
    ] {
        let BrokerView::Failed { error, .. } = broker(&s.engine) else {
            panic!("a stall was kept: {:?}", broker(&s.engine));
        };
        assert_eq!(error, sentence);
    }
}

/// Each reply that is not a board has a sentence that holds for it: an empty reply, a length over
/// the limit that was never read, headers that don't parse, a body that stops short and a body
/// that is not a board. `{address}` in a sentence stands for the fake's address.
#[tokio::test]
async fn each_reply_that_is_not_a_board_has_a_sentence_true_for_it() {
    let cases = [
        (
            "HTTP/1.1 204 No Content\r\n\r\n",
            "The Fleet service answered HTTP 204 with an empty reply.",
        ),
        (
            "HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n",
            "The Fleet service answered HTTP 200 with an empty reply.",
        ),
        (
            "HTTP/1.1 200 OK\r\ncontent-length: 9000000\r\n\r\n",
            "The Fleet service's reply says it is larger than 8 MiB, so this app didn't read its body.",
        ),
        (
            "HTTP/1.1 200 OK\r\nnot a header\r\n\r\n",
            "Couldn't read a reply from the Fleet service at {address}.",
        ),
        (
            "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"now_ms\"",
            "Couldn't read the whole reply from the Fleet service at {address}.",
        ),
        (
            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n[]",
            "The Fleet service sent a reply this app can't read as a board (line 1, column 2).",
        ),
    ];
    for (answer, sentence) in cases {
        let address = raw(answer).await;
        let s = setup();
        s.engine.set_broker(&address, &s.token).unwrap();
        s.engine.poll_broker().await;
        let BrokerView::Failed { error, .. } = broker(&s.engine) else {
            panic!("{answer:?} was kept: {:?}", broker(&s.engine));
        };
        assert_eq!(error, sentence.replace("{address}", &address), "{answer:?}");
    }
}

/// A token file over 64 KiB is refused before any request, and a reply over 8 MiB is refused
/// while it is received: of a 64 MiB reply, the fake hands out less than 24 MiB.
#[tokio::test]
async fn a_token_file_or_a_reply_over_its_limit_is_refused() {
    const KIB: usize = 1024;
    let seen = Seen::default();
    let counter = seen.clone();
    let address = common::serve(Router::new().fallback(move |headers: HeaderMap| {
        let counter = counter.clone();
        async move {
            counter.record(&headers);
            reply(StatusCode::OK, board(1).to_string())
        }
    }))
    .await;
    let s = setup();
    std::fs::write(&s.token, "a".repeat(64 * KIB + 1)).unwrap();
    s.engine.set_broker(&address, &s.token).unwrap();
    s.engine.poll_broker().await;
    let BrokerView::Failed { error, .. } = broker(&s.engine) else {
        panic!("a large token file was used: {:?}", broker(&s.engine));
    };
    assert_eq!(
        error,
        format!("The Fleet token file {} is larger than 64 KiB.", s.token)
    );
    assert_eq!(seen.count(), 0, "a request was sent");

    // Just over the limit, in one reply with its length up front.
    let over = format!("{{\"now_ms\": 1, \"pad\": \"{}\"}}", "a".repeat(8 * KIB * KIB));
    let address = common::serve(Router::new().fallback(move || {
        let over = over.clone();
        async move { reply(StatusCode::OK, over) }
    }))
    .await;
    let s = setup();
    s.engine.set_broker(&address, &s.token).unwrap();
    s.engine.poll_broker().await;
    let BrokerView::Failed { error, .. } = broker(&s.engine) else {
        panic!("a large reply was kept: {:?}", broker(&s.engine));
    };
    assert_eq!(
        error,
        "The Fleet service's reply says it is larger than 8 MiB, so this app didn't read its body."
    );

    // A reply of up to 64 MiB, sent in 64 KiB pieces with no length up front.
    let handed = Arc::new(AtomicUsize::new(0));
    let count = handed.clone();
    let address = common::serve(Router::new().fallback(move || {
        let count = count.clone();
        async move {
            let pieces = futures::stream::iter(0..1024).map(move |n| {
                count.fetch_add(64 * KIB, Ordering::SeqCst);
                let piece = if n == 0 {
                    "{\"pad\": \"".to_owned()
                } else {
                    String::new()
                };
                Ok::<_, std::convert::Infallible>(piece + &"a".repeat(64 * KIB))
            });
            Response::new(axum::body::Body::from_stream(pieces))
        }
    }))
    .await;
    let s = setup();
    s.engine.set_broker(&address, &s.token).unwrap();
    s.engine.poll_broker().await;
    let BrokerView::Failed { error, .. } = broker(&s.engine) else {
        panic!("a long reply was kept: {:?}", broker(&s.engine));
    };
    assert_eq!(error, "The Fleet service sent a reply larger than 8 MiB.");
    let sent = handed.load(Ordering::SeqCst);
    assert!(
        sent < 24 * KIB * KIB,
        "the app read {sent} bytes of a reply it refuses at 8 MiB"
    );
}

type Latch = Arc<(Mutex<bool>, std::sync::Condvar)>;

/// Opens the latch when dropped, so a failing test still frees a held read and the runtime can
/// shut down.
struct Opener(Latch);

impl Drop for Opener {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }
}

fn wait_open(latch: &Latch) {
    let (open, opened) = &**latch;
    drop(opened.wait_while(open.lock().unwrap(), |open| !*open).unwrap());
}

/// A token hook that holds the first token read until `held` is dropped and counts every read.
struct Held {
    held: Opener,
    submitted: Arc<AtomicUsize>,
    /// Receives once when the first read is held.
    starts: mpsc::UnboundedReceiver<()>,
    hook: Arc<dyn Fn() + Send + Sync>,
}

fn hold_first_read() -> Held {
    let latch: Latch = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let submitted = Arc::new(AtomicUsize::new(0));
    let (started, starts) = mpsc::unbounded_channel();
    let (held, count) = (Opener(latch.clone()), submitted.clone());
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            started.send(()).unwrap();
            wait_open(&latch);
        }
    });
    Held {
        held,
        submitted,
        starts,
        hook,
    }
}

/// While a token read has not returned, a new poll starts no other one and says so. Once the read
/// returns, the next poll reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_token_read_at_a_time() {
    let (address, _arrivals) = fast(1).await;
    let Held {
        held,
        submitted,
        mut starts,
        hook,
    } = hold_first_read();
    let s = loaded_with(Some(&address), |engine| engine.with_token_hook(hook));
    let polling = s.engine.clone();
    let first = tokio::spawn(async move { polling.poll_broker().await });
    starts.recv().await.unwrap();
    s.engine.poll_broker().await;
    s.engine.poll_broker().await;
    assert_eq!(
        submitted.load(Ordering::SeqCst),
        1,
        "a poll read the token while one was held"
    );
    let BrokerView::Failed { error, .. } = broker(&s.engine) else {
        panic!("a poll behind a held read: {:?}", broker(&s.engine));
    };
    assert_eq!(
        error,
        format!(
            "The earlier read of the Fleet token file {} has not finished, so this read sent nothing.",
            s.token
        )
    );
    drop(held);
    first.await.unwrap();
    s.engine.poll_broker().await;
    assert_eq!(submitted.load(Ordering::SeqCst), 2);
    assert!(
        matches!(broker(&s.engine), BrokerView::Current { .. }),
        "{:?}",
        broker(&s.engine)
    );
}

/// A token read that never returns, under one setting, holds back no read under the next one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_token_read_does_not_hold_back_a_new_setting() {
    let (address, _arrivals) = fast(1).await;
    let Held {
        held,
        submitted,
        mut starts,
        hook,
    } = hold_first_read();
    let s = loaded_with(Some(&address), |engine| engine.with_token_hook(hook));
    let polling = s.engine.clone();
    let stalled = tokio::spawn(async move { polling.poll_broker().await });
    starts.recv().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let other = dir.path().join("token").display().to_string();
    std::fs::write(&other, TOKEN).unwrap();
    s.engine.set_broker(&address, &other).unwrap();
    s.engine.poll_broker().await;
    assert_eq!(
        submitted.load(Ordering::SeqCst),
        2,
        "the new setting's token was not read"
    );
    assert!(!stalled.is_finished(), "the first read returned");
    assert!(
        matches!(broker(&s.engine), BrokerView::Current { .. }),
        "{:?}",
        broker(&s.engine)
    );
    drop(held);
    stalled.await.unwrap();
}

/// A setting saved while a token read is held: the read sends nothing to the old broker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_sends_nothing_to_a_broker_replaced_during_its_token_read() {
    let (old, mut old_arrivals) = fast(1).await;
    let (new, _new_arrivals) = fast(3).await;
    let Held {
        held, mut starts, hook, ..
    } = hold_first_read();
    let s = loaded_with(Some(&old), |engine| engine.with_token_hook(hook));
    let polling = s.engine.clone();
    let first = tokio::spawn(async move { polling.poll_broker().await });
    starts.recv().await.unwrap();
    s.engine.set_broker(&new, &s.token).unwrap();
    drop(held);
    first.await.unwrap();
    assert!(old_arrivals.try_recv().is_err(), "the old broker received a request");
    assert_eq!(broker(&s.engine), BrokerView::Checking { address: new });
}

/// Demo data turned on while a live read waits for its token file: the read sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_sends_nothing_once_demo_data_is_on() {
    let (address, mut arrivals) = fast(1).await;
    let Held {
        held, mut starts, hook, ..
    } = hold_first_read();
    let s = loaded_with(Some(&address), |engine| engine.with_token_hook(hook));
    let polling = s.engine.clone();
    let first = tokio::spawn(async move { polling.poll_broker().await });
    tokio::time::timeout(LOST, starts.recv())
        .await
        .expect("the token read never started")
        .unwrap();
    s.engine.set_demo_mode(true).unwrap();
    drop(held);
    first.await.unwrap();
    assert!(
        arrivals.try_recv().is_err(),
        "the broker received a request with demo data on"
    );
}

/// A new token file for the same address is a new setting: the board read under the old one goes,
/// and the view is checking again, so a sentence about it names the setting, not the address.
#[tokio::test]
async fn a_new_token_file_for_the_same_address_checks_again() {
    let (address, _arrivals) = fast(1).await;
    let s = setup();
    s.engine.set_broker(&address, &s.token).unwrap();
    s.engine.poll_broker().await;
    current(&s.engine);
    let other = format!("{}-other", s.token);
    std::fs::write(&other, TOKEN).unwrap();
    s.engine.set_broker(&address, &other).unwrap();
    assert_eq!(broker(&s.engine), BrokerView::Checking { address });
}
