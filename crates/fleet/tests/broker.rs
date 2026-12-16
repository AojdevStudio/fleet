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

/// 16 characters, the shortest token the app looks for in a board.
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
            format!("The Fleet token file {} is empty.", path("empty")),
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
            format!(
                "The Fleet token file {} holds a character an HTTP header can't carry, such as a line break.",
                path("binary")
            ),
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

/// A fake broker that answers `id`'s board at once and sends each arrival on the channel.
async fn fast(id: u64) -> (String, mpsc::UnboundedReceiver<usize>) {
    let (arrived, arrivals) = mpsc::unbounded_channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let address = common::serve(Router::new().fallback(move || {
        let (arrived, calls) = (arrived.clone(), calls.clone());
        async move {
            arrived.send(calls.fetch_add(1, Ordering::SeqCst)).unwrap();
            reply(StatusCode::OK, board(id).to_string())
        }
    }))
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

/// A token file that is a named pipe gets its own sentence and does not hold the poll loop, so a
/// later save of a good setting is read.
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
        .expect("the good setting was not read")
        .unwrap();
    running.abort();
}

/// Where a test puts the token in a board.
type Place = (&'static str, fn(&mut serde_json::Value));

/// A valid board that holds the token anywhere, plainly or JSON-escaped, is refused with a fixed
/// sentence, and nothing of it reaches the view.
#[tokio::test]
async fn a_board_that_holds_the_token_is_refused() {
    let places: [Place; 8] = [
        ("project", |b| b["requests"][0]["project"] = json!(TOKEN)),
        ("model", |b| {
            b["requests"][0]["model"] = json!(format!("demo/{TOKEN}-model"))
        }),
        ("key", |b| b["requests"][0]["key"] = json!(TOKEN)),
        ("environment", |b| {
            b["holds"]["k1"] = json!(TOKEN);
            b["requests"][0]["environment"] = json!(TOKEN);
        }),
        ("verdict", |b| b["requests"][0]["verdicts"] = json!({ TOKEN: "busy" })),
        ("host", |b| {
            b["policy"]["hosts"] = json!({ TOKEN: b["policy"]["hosts"]["rack"].clone() })
        }),
        ("policy environment", |b| {
            let rack = &mut b["policy"]["hosts"]["rack"]["environments"];
            *rack = json!({ TOKEN: rack["env-box"].clone() });
        }),
        ("policy project", |b| {
            b["policy"]["hosts"]["rack"]["environments"]["env-box"]["projects"] = json!([TOKEN]);
        }),
    ];
    let body = Arc::new(Mutex::new(String::new()));
    let served = body.clone();
    let address = common::serve(Router::new().fallback(move || {
        let served = served.clone();
        async move { reply(StatusCode::OK, served.lock().unwrap().clone()) }
    }))
    .await;
    for (place, put) in places {
        for escaped in [false, true] {
            let mut sent = board(1);
            put(&mut sent);
            let text = sent.to_string();
            let text = if escaped {
                text.replace(TOKEN, "\\u0066ictional-\\u0074okens")
            } else {
                text
            };
            *body.lock().unwrap() = text;
            let s = setup();
            s.engine.set_broker(&address, &s.token).unwrap();
            s.engine.poll_broker().await;
            let shown = serde_json::to_string(&s.engine.view()).unwrap();
            assert!(
                !shown.contains(TOKEN),
                "{place}, escaped {escaped}: the view shows the token"
            );
            let BrokerView::Failed { error, last, .. } = broker(&s.engine) else {
                panic!("{place}, escaped {escaped}: kept {:?}", broker(&s.engine));
            };
            assert_eq!(
                error,
                "The Fleet service sent a board that holds its token, so this app did not keep it."
            );
            assert_eq!(last, None);
        }
    }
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
    assert_eq!(arrivals.recv().await.unwrap(), 0);
    let next = tokio::time::timeout(LOST, arrivals.recv()).await;
    assert_eq!(next.expect("the refresh was lost").unwrap(), 1);
    running.abort();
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

    // Just over the limit, in one reply.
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
    assert_eq!(error, "The Fleet service sent a board larger than 8 MiB.");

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
    assert_eq!(error, "The Fleet service sent a board larger than 8 MiB.");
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

/// While a token read has not returned, a new poll starts no other one and says so. Once the read
/// returns, the next poll reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_token_read_at_a_time() {
    let (address, _arrivals) = fast(1).await;
    let latch: Latch = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let submitted = Arc::new(AtomicUsize::new(0));
    let (started, mut starts) = mpsc::unbounded_channel();
    let (held, count) = (Opener(latch.clone()), submitted.clone());
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            started.send(()).unwrap();
            wait_open(&latch);
        }
    });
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

/// A token under 16 characters is not looked for in the board: the broker accepts the token `a`,
/// and a board that names the machine `rack` is kept.
#[tokio::test]
async fn a_short_token_is_used_and_not_looked_for_in_the_board() {
    let (address, _arrivals) = fast(1).await;
    let s = loaded(Some(&address));
    std::fs::write(&s.token, "a").unwrap();
    s.engine.poll_broker().await;
    let (_, read) = current(&s.engine);
    assert!(read.board.policy.hosts.contains_key("rack"));
}
