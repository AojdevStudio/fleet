//! Exercise the scheduler client's request and error policy through the `fleet` command.

#![expect(clippy::unwrap_used, reason = "a test fails loudly on a broken fixture")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::StatusCode;
use axum::response::Redirect;
use axum::routing::get;
use axum::{Json, Router};
use fleet_sched::api::ErrorBody;
use tokio::net::TcpListener;
use tokio::process::Command;

const TOKEN: &str = "fixture-token";

fn capacity(server: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fleet"));
    command
        .env_clear()
        .env("FLEET_TOKEN", TOKEN)
        .env("NO_PROXY", "*")
        .args(["--server", server, "capacity", "--json"]);
    command
}

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

#[tokio::test]
async fn client_rejects_redirects() {
    let reached = Arc::new(AtomicBool::new(false));
    let destination = Router::new().route(
        "/next",
        get({
            let reached = Arc::clone(&reached);
            move || async move {
                reached.store(true, Ordering::Relaxed);
                Json(Vec::<()>::new())
            }
        }),
    );
    let other = serve(destination.clone()).await;
    let mut followed = Vec::new();
    let mut outputs = Vec::new();
    for (target, location) in [
        ("same origin", "/next".to_owned()),
        ("other origin", format!("{other}/next")),
    ] {
        let server = serve(destination.clone().route(
            "/v1/capacity",
            get(move || async move { Redirect::temporary(&location) }),
        ))
        .await;
        outputs.push(capacity(&server).output().await.unwrap());
        if reached.swap(false, Ordering::Relaxed) {
            followed.push(target);
        }
    }
    assert!(followed.is_empty(), "The client followed redirects to {followed:?}.");
    for output in outputs {
        assert!(!output.status.success());
        assert_eq!(
            output.stderr,
            b"The service answered with a redirect (307 Temporary Redirect).\n"
        );
    }
}

#[tokio::test]
async fn client_ignores_proxy_environment() {
    let reached = Arc::new(AtomicBool::new(false));
    let proxy = serve(Router::new().fallback({
        let reached = Arc::clone(&reached);
        move || async move {
            reached.store(true, Ordering::Relaxed);
            StatusCode::BAD_GATEWAY
        }
    }))
    .await;
    let server = serve(Router::new().route("/v1/capacity", get(|| async { Json(Vec::<()>::new()) }))).await;
    let output = capacity(&server)
        .env("NO_PROXY", "")
        .env("HTTP_PROXY", proxy)
        .output()
        .await
        .unwrap();
    assert!(
        !reached.load(Ordering::Relaxed),
        "The client contacted the environment proxy."
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"[]\n");
}

#[tokio::test]
async fn client_hides_untyped_error_body() {
    let server = serve(Router::new().route("/v1/capacity", get(|| async { (StatusCode::BAD_GATEWAY, TOKEN) }))).await;
    let output = capacity(&server).output().await.unwrap();
    assert!(!output.status.success());
    assert!(
        output.stderr == b"The service answered 502 Bad Gateway.\n",
        "Expected only the status for an untyped error."
    );
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn client_hides_token_in_typed_error() {
    let server = serve(Router::new().route(
        "/v1/capacity",
        get(|| async {
            let body = ErrorBody {
                error: format!("Unexpected value {TOKEN}."),
            };
            (StatusCode::BAD_REQUEST, Json(body))
        }),
    ))
    .await;
    let output = capacity(&server).output().await.unwrap();
    assert!(!output.status.success());
    assert!(
        output.stderr == b"The service answered 400 Bad Request.\n",
        "Expected only the status for an error containing the token."
    );
    assert!(output.stdout.is_empty());
}
