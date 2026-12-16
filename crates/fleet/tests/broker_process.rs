#![expect(clippy::unwrap_used, reason = "tests fail at the assertion site")]
//! Broker reads under process-wide state: proxy variables, no HOME, and a global log subscriber
//! that captures every line. Its own test binary with one test, so nothing else runs beside that
//! state. Fake brokers on loopback, temporary files and fictional names only.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use fleet::broker::view::BrokerView;
use fleet::engine::{Engine, MemorySecrets};
use serde_json::json;

fn board() -> String {
    json!({
        "now_ms": 1,
        "policy": { "cores_per_thread": 1, "mb_per_thread": 1000, "hosts": {} },
        "holds": {},
        "totals": { "requests": 0, "waiting": 0, "held": 0, "finished": 0, "withdrawn": 0, "ran_locally": 0, "future_dated": 0 },
        "requests": [],
    })
    .to_string()
}

fn reply(status: StatusCode, body: String) -> Response {
    (status, [("connection", "close")], body).into_response()
}

/// An engine with a temporary config and a missing inventory, set to read `address` with the
/// token file `token_file`. `dir`'s `token` file holds `token`.
fn engine(dir: &tempfile::TempDir, address: &str, token: &str, token_file: &str) -> Engine {
    let engine = Engine::load(dir.path().join("config.json"), Arc::new(MemorySecrets::default())).unwrap();
    engine
        .set_inventory_path(Some(dir.path().join("missing.toml").display().to_string()))
        .unwrap();
    std::fs::write(dir.path().join("token"), token).unwrap();
    engine.set_broker(address, token_file).unwrap();
    engine
}

/// Every log line at every level, from every thread.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn broker_reads_under_process_wide_state() {
    let captured = Captured::default();
    let writer = captured.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    )
    .unwrap();

    // A proxy set in the environment receives nothing.
    let proxied = Arc::new(AtomicUsize::new(0));
    let seen = proxied.clone();
    let proxy = common::serve(Router::new().fallback(move || {
        let seen = seen.clone();
        async move {
            seen.fetch_add(1, Ordering::SeqCst);
            reply(StatusCode::BAD_GATEWAY, String::new())
        }
    }))
    .await;
    // SAFETY: this binary runs one test on one thread, and no other thread reads the environment.
    unsafe {
        for name in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            std::env::set_var(name, &proxy);
        }
        for name in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(name);
        }
    }
    let address = common::serve(Router::new().fallback(|| async { reply(StatusCode::OK, board()) })).await;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token").display().to_string();
    let e = engine(&dir, &address, "fictional-token", &token);
    e.poll_broker().await;
    assert_eq!(proxied.load(Ordering::SeqCst), 0, "the read went through the proxy");
    assert!(
        matches!(e.view().broker, BrokerView::Current { .. }),
        "{:?}",
        e.view().broker
    );

    // With no HOME, or an empty one, a token file under ~/ has its own sentence and sends nothing,
    // and an absolute token file is read.
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = asked.clone();
    let counted = common::serve(Router::new().fallback(move || {
        let seen = seen.clone();
        async move {
            seen.fetch_add(1, Ordering::SeqCst);
            reply(StatusCode::OK, board())
        }
    }))
    .await;
    let (home, cwd) = (std::env::var_os("HOME"), std::env::current_dir().unwrap());
    // An empty HOME once made `~/token` the working folder's `token`, so one waits there.
    let working = tempfile::tempdir().unwrap();
    std::fs::write(working.path().join("token"), "fictional-token").unwrap();
    std::env::set_current_dir(working.path()).unwrap();
    for empty in [false, true] {
        // SAFETY: as above.
        unsafe {
            if empty {
                std::env::set_var("HOME", "");
            } else {
                std::env::remove_var("HOME");
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let e = engine(&dir, &counted, "fictional-token", "~/token");
        e.poll_broker().await;
        let BrokerView::Failed { error, .. } = e.view().broker else {
            panic!("no board without HOME (empty {empty}): {:?}", e.view().broker);
        };
        assert_eq!(
            error,
            "HOME is not set to an absolute folder, so the Fleet token file ~/token can't be found."
        );
        assert_eq!(
            asked.load(Ordering::SeqCst),
            0,
            "empty HOME {empty}: a request was sent"
        );
    }
    // SAFETY: as above.
    unsafe { std::env::remove_var("HOME") };
    let dir = tempfile::tempdir().unwrap();
    let absolute = dir.path().join("token").display().to_string();
    let e = engine(&dir, &counted, "fictional-token", &absolute);
    e.poll_broker().await;
    assert!(
        matches!(e.view().broker, BrokerView::Current { .. }),
        "an absolute token file needs no HOME: {:?}",
        e.view().broker
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    std::env::set_current_dir(cwd).unwrap();
    if let Some(home) = home {
        // SAFETY: as above.
        unsafe { std::env::set_var("HOME", home) };
    }

    // A reply that echoes the token, plainly and escaped, in a refusal or in a board that does not
    // parse, puts nothing from the service in the view or in the log.
    let secret = r#"echo-me"tok\en"#;
    let escaped = serde_json::to_string(secret).unwrap();
    let echo = format!("{{\"error\": \"{secret} {escaped} was refused\", \"board\": {escaped}}}");
    for (status, body) in [
        (StatusCode::BAD_REQUEST, echo.clone()),
        (StatusCode::OK, echo.clone()),
        (StatusCode::OK, format!("{{\"now_ms\": {escaped}")),
    ] {
        let address = common::serve(Router::new().fallback(move || {
            let body = body.clone();
            async move { reply(status, body) }
        }))
        .await;
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token").display().to_string();
        let e = engine(&dir, &address, secret, &token);
        e.poll_broker().await;
        let BrokerView::Failed { error, .. } = e.view().broker else {
            panic!("an echo is not a board: {:?}", e.view().broker);
        };
        let shown = serde_json::to_string(&e.view()).unwrap();
        let logged = captured.text();
        assert!(logged.contains(&error), "the read logged its error: {logged}");
        for (place, text) in [("view", &shown), ("log", &logged)] {
            for leak in ["echo-me", "tok\\en", "refused", "\"board\""] {
                assert!(!text.contains(leak), "the {place} shows {leak}: {error}");
            }
        }
        let fixed = error == format!("The Fleet service answered HTTP {}.", status.as_u16())
            || error.starts_with("The Fleet service sent a reply this app can't read as a board (line 1, column ");
        assert!(fixed, "{error}");
    }

    // A read that fails after its setting was replaced is dropped, and writes no log line. A
    // failure under the current setting writes one, with the address it read.
    let (arrived, release) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    let (signal, wait) = (arrived.clone(), release.clone());
    let replaced = common::serve(Router::new().fallback(move || {
        let (signal, wait) = (signal.clone(), wait.clone());
        async move {
            signal.notify_one();
            wait.notified().await;
            reply(StatusCode::INTERNAL_SERVER_ERROR, String::new())
        }
    }))
    .await;
    let refusing =
        common::serve(Router::new().fallback(|| async { reply(StatusCode::FORBIDDEN, String::new()) })).await;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token").display().to_string();
    let e = Arc::new(engine(&dir, &replaced, "fictional-token", &token));
    let polling = e.clone();
    let old = tokio::spawn(async move { polling.poll_broker().await });
    tokio::time::timeout(std::time::Duration::from_secs(10), arrived.notified())
        .await
        .expect("the first read never reached the broker");
    e.set_broker(&refusing, &token).unwrap();
    let before = captured.text().len();
    release.notify_one();
    old.await.unwrap();
    let after = captured.text()[before..].to_owned();
    assert!(
        !after.contains("failed"),
        "a replaced setting's failure was logged: {after}"
    );
    e.poll_broker().await;
    let after = captured.text()[before..].to_owned();
    assert!(
        after.contains(&format!(
            "Fleet broker read of {refusing} failed: The Fleet service answered HTTP 403."
        )),
        "the current setting's failure: {after}"
    );
    assert!(!after.contains(&replaced), "the replaced address was logged: {after}");

    // A token file problem shows its path on screen, and the log names only the address.
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("fictional-missing-token").display().to_string();
    let e = engine(&dir, &refusing, "fictional-token", &missing);
    let before = captured.text().len();
    e.poll_broker().await;
    let BrokerView::Failed { error, .. } = e.view().broker else {
        panic!("a missing token file is not a board: {:?}", e.view().broker);
    };
    assert_eq!(error, format!("The Fleet token file {missing} doesn't exist."));
    let after = captured.text()[before..].to_owned();
    assert!(
        after.contains(&format!(
            "Fleet broker read of {refusing} failed: The token file doesn't exist."
        )),
        "{after}"
    );
    assert!(
        !after.contains("fictional-missing-token"),
        "the log holds the token file path: {after}"
    );
    assert!(!captured.text().contains("~/token"), "the log holds a token file path");
}
