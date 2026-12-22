//! Service-layer tests for strict `/v1` route registration and the second-layer default-deny
//! middleware.
//!
//! These tests live inside `service` so the test-only hooks (`map_router`, `register_route`,
//! `replace_router`) remain `#[cfg(test)]` and never compile into production builds or binaries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::routing::{get, head};
use tokio::net::TcpListener;
use tower::ServiceExt;

use super::registry::{RegisteredEndpoint, ServiceRouter, axum_method};
use super::{PreparedService, RouteInventoryError, prepare, serve_on};
use crate::config::ServiceConfig;
use crate::core::auth::Route;

const STANDARD_POLICY: &str = r#"
[policy]
stale_after_ms = 15000
lease_ms = 30000
requeue_margin_ms = 10000
start_within_ms = 120000
aging_interval_ms = 60000
hold_after_ms = 600000
near_best_percent = 20
tick_ms = 1000
observe_every_ms = 3000
heartbeat_every_ms = 5000
"#;

const ROLE_CREDENTIALS: &str = r#"
[[credentials]]
name = "client-ci"
role = "client"
token_file = "client.token"

[[credentials]]
name = "worker-mac"
role = "worker"
machine = "mac-build-01"
token_file = "worker-mac.token"

[[credentials]]
name = "operator-alice"
role = "operator"
token_file = "operator-alice.token"
"#;

const DEFAULT_MACHINES: &str = r#"
[[machines]]
id = "mac-build-01"
os = "macos"
arch = "arm64"
trust = "trusted"
cores = 8
load_knee = 2.0
swap_limit_mib = 1024
work_volume = "/"
speed = 1.0
link_mib_per_s = 100
"#;

fn fixture_config(token_files: &[(&str, &str)]) -> (tempfile::TempDir, ServiceConfig) {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in token_files {
        std::fs::write(dir.path().join(name), format!("{content}\n")).unwrap();
    }
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("classes.toml"),
        dir.path().join("classes.toml"),
    )
    .unwrap();
    let toml_path = dir.path().join("service.toml");
    std::fs::write(
        &toml_path,
        format!(
            r#"
listen = "127.0.0.1:0"
data = "data"
classes = "classes.toml"
{STANDARD_POLICY}
{ROLE_CREDENTIALS}
{DEFAULT_MACHINES}
"#
        ),
    )
    .unwrap();
    let config = ServiceConfig::load(&toml_path).unwrap();
    (dir, config)
}

fn prepare_fixture() -> (tempfile::TempDir, PreparedService) {
    let (dir, config) = fixture_config(&[
        ("client.token", "tok-client-svc-001"),
        ("worker-mac.token", "tok-worker-mac-svc-002"),
        ("operator-alice.token", "tok-op-alice-svc-003"),
    ]);
    let prepared = prepare(config).unwrap();
    (dir, prepared)
}

#[tokio::test]
async fn protect_accepts_exact_production_inventory() {
    let (_dir, prepared) = prepare_fixture();
    assert_eq!(prepared.v1_routes().len(), 26);
    assert_eq!(prepared.routes().len(), 27);
    assert!(prepared.routes().contains(&RegisteredEndpoint::new("GET", "/health")));
    let guarded = prepared.protect();
    assert!(guarded.is_ok(), "production inventory must pass protect(): {guarded:?}");
}

/// Reads the methods that are really attached to each path from axum's own `405` answer, which
/// lists them in `Allow`, and compares them with the hand-written route table. The inventory
/// takes no part, so a handler attached behind its back fails here.
#[tokio::test]
async fn attached_methods_match_the_route_table() {
    let mut expected: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let table = Route::ALL
        .iter()
        .map(|route| (route.method().to_string(), format!("/v1{}", route.path())));
    for (method, path) in table.chain([("GET".to_owned(), "/health".to_owned())]) {
        let methods = expected.entry(path).or_default();
        if method == "GET" {
            // axum answers HEAD with the GET handler.
            methods.insert("HEAD".to_owned());
        }
        methods.insert(method);
    }

    let (_dir, prepared) = prepare_fixture();
    let router = prepared.router.into_axum_router(Arc::clone(&prepared.app));
    for (path, methods) in expected {
        let uri = path.replace(['{', '}'], "");
        let request = Request::builder()
            .method("PROBE")
            .uri(&uri)
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
        let allow = response.headers().get(header::ALLOW).unwrap().to_str().unwrap();
        let attached: BTreeSet<String> = allow.split(',').map(str::to_owned).collect();
        assert_eq!(attached, methods, "{path}");

        // `Allow` looks the same for axum's own HEAD answer and for a HEAD handler that someone
        // attached. axum panics on a second handler for one method, so attaching ours shows that
        // no other was there.
        #[expect(clippy::disallowed_methods, reason = "probes the router for a hidden HEAD handler")]
        let probed = router.clone().route(&path, head(|| async { StatusCode::IM_A_TEAPOT }));
        let request = Request::builder().method("HEAD").uri(&uri).body(Body::empty()).unwrap();
        let response = probed.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::IM_A_TEAPOT, "{path}");
    }
}

#[tokio::test]
async fn protect_refuses_unlisted_non_v1_registration() {
    let (_dir, prepared) = prepare_fixture();
    let err = prepared
        .register_route(Method::GET, "/debug", || async { "unlisted" })
        .register_route(Method::POST, "/health", || async { "unlisted-method" })
        .register_route(Method::GET, "/metrics", || async { "unlisted" })
        .protect()
        .unwrap_err();

    let expected_unlisted = BTreeSet::from([
        RegisteredEndpoint::new("GET", "/debug"),
        RegisteredEndpoint::new("POST", "/health"),
        RegisteredEndpoint::new("GET", "/metrics"),
    ]);
    assert_eq!(
        err,
        RouteInventoryError {
            unlisted: expected_unlisted,
            missing: BTreeSet::new(),
            duplicates: BTreeSet::new(),
        }
    );
    let message = err.to_string();
    assert!(message.contains("GET /debug"), "{message}");
    assert!(message.contains("POST /health"), "{message}");
    assert!(message.contains("GET /metrics"), "{message}");
}

#[tokio::test]
async fn protect_refuses_unlisted_v1_registration() {
    let (_dir, prepared) = prepare_fixture();
    let err = prepared
        .register_route(Method::GET, "/v1/extra", || async { "unlisted" })
        .register_route(Method::DELETE, "/v1/jobs", || async { "unlisted" })
        .register_route(Method::GET, "/{*rest}", || async { "wildcard" })
        .protect()
        .unwrap_err();

    let expected_unlisted = BTreeSet::from([
        RegisteredEndpoint::new("GET", "/v1/extra"),
        RegisteredEndpoint::new("DELETE", "/v1/jobs"),
        RegisteredEndpoint::new("GET", "/{*rest}"),
    ]);
    assert_eq!(
        err,
        RouteInventoryError {
            unlisted: expected_unlisted,
            missing: BTreeSet::new(),
            duplicates: BTreeSet::new(),
        }
    );
    let message = err.to_string();
    assert!(message.contains("GET /v1/extra"), "{message}");
    assert!(message.contains("DELETE /v1/jobs"), "{message}");
    assert!(message.contains("GET /{*rest}"), "{message}");
}

#[tokio::test]
async fn protect_refuses_missing_table_route() {
    let (_dir, prepared) = prepare_fixture();
    let mut incomplete = ServiceRouter::new().register(Method::GET, "/health", || async { "ok" });
    for &route in Route::ALL {
        if route == Route::JobResolve {
            continue;
        }
        incomplete = incomplete.register(axum_method(route.method()), format!("/v1{}", route.path()), || async {
            "stub"
        });
    }

    let err = prepared.replace_router(incomplete).protect().unwrap_err();
    assert_eq!(
        err,
        RouteInventoryError {
            unlisted: BTreeSet::new(),
            missing: BTreeSet::from([RegisteredEndpoint::new("POST", "/v1/jobs/{id}/resolve")]),
            duplicates: BTreeSet::new(),
        }
    );
    assert!(err.to_string().contains("POST /v1/jobs/{id}/resolve"), "{err}");
}

#[tokio::test]
async fn protect_refuses_duplicate_v1_registration() {
    let (_dir, prepared) = prepare_fixture();
    let err = prepared
        .register_route(Method::GET, "/v1/capacity", || async { "duplicate" })
        .protect()
        .unwrap_err();

    assert_eq!(
        err,
        RouteInventoryError {
            unlisted: BTreeSet::new(),
            missing: BTreeSet::new(),
            duplicates: BTreeSet::from([RegisteredEndpoint::new("GET", "/v1/capacity")]),
        }
    );
    assert!(err.to_string().contains("GET /v1/capacity"), "{err}");
}

/// Behavioural proof that the outermost `/v1` middleware is default-deny regardless of how a
/// handler is attached to the router: `.route`, `.nest` under `/v1`, `.merge`, or `.fallback`.
#[tokio::test]
async fn default_deny_blocks_unlisted_v1_handlers_regardless_of_registration() {
    let client_tok = "tok-client-dd-001";
    let worker_mac_tok = "tok-worker-mac-dd-002";
    let op_alice_tok = "tok-op-alice-dd-004";

    let route_hits = Arc::new(AtomicUsize::new(0));
    let nest_direct_hits = Arc::new(AtomicUsize::new(0));
    let nest_sub_hits = Arc::new(AtomicUsize::new(0));
    let merge_hits = Arc::new(AtomicUsize::new(0));
    let fallback_hits = Arc::new(AtomicUsize::new(0));

    let (_dir, config) = fixture_config(&[
        ("client.token", client_tok),
        ("worker-mac.token", worker_mac_tok),
        ("operator-alice.token", op_alice_tok),
    ]);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let service = prepare(config)
        .unwrap()
        .map_router({
            let route_hits = Arc::clone(&route_hits);
            let nest_direct_hits = Arc::clone(&nest_direct_hits);
            let nest_sub_hits = Arc::clone(&nest_sub_hits);
            let merge_hits = Arc::clone(&merge_hits);
            let fallback_hits = Arc::clone(&fallback_hits);
            // Test-only bypass of ServiceRouter to prove the outermost `/v1` default-deny layer
            // blocks `.route`, `.nest`, `.merge`, and `.fallback` at runtime.
            #[expect(
                clippy::disallowed_methods,
                reason = "unit test proves runtime default-deny blocks direct axum Router attachments"
            )]
            move |router| {
                router
                    .route(
                        "/v1/extra",
                        get(move || {
                            let route_hits = Arc::clone(&route_hits);
                            async move {
                                route_hits.fetch_add(1, Ordering::SeqCst);
                                "reached-route"
                            }
                        }),
                    )
                    .nest(
                        "/v1",
                        Router::new().route(
                            "/nested-direct",
                            get(move || {
                                let nest_direct_hits = Arc::clone(&nest_direct_hits);
                                async move {
                                    nest_direct_hits.fetch_add(1, Ordering::SeqCst);
                                    "reached-nest-direct"
                                }
                            }),
                        ),
                    )
                    .nest(
                        "/v1/nested",
                        Router::new().route(
                            "/extra",
                            get(move || {
                                let nest_sub_hits = Arc::clone(&nest_sub_hits);
                                async move {
                                    nest_sub_hits.fetch_add(1, Ordering::SeqCst);
                                    "reached-nest-sub"
                                }
                            }),
                        ),
                    )
                    .merge(Router::new().route(
                        "/v1/merged",
                        get(move || {
                            let merge_hits = Arc::clone(&merge_hits);
                            async move {
                                merge_hits.fetch_add(1, Ordering::SeqCst);
                                "reached-merge"
                            }
                        }),
                    ))
                    .fallback(move || {
                        let fallback_hits = Arc::clone(&fallback_hits);
                        async move {
                            fallback_hits.fetch_add(1, Ordering::SeqCst);
                            "reached-fallback"
                        }
                    })
            }
        })
        .protect()
        .unwrap();

    let handle = tokio::spawn(async move {
        let _ = serve_on(listener, service).await;
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let credentials = [
        ("client", client_tok),
        ("operator", op_alice_tok),
        ("worker", worker_mac_tok),
    ];
    let unlisted_targets: [(&str, &str, &Arc<AtomicUsize>); 6] = [
        ("/v1/extra", ".route(/v1/extra)", &route_hits),
        ("/v1/nested-direct", ".nest(/v1, /nested-direct)", &nest_direct_hits),
        ("/v1/nested/extra", ".nest(/v1/nested, /extra)", &nest_sub_hits),
        ("/v1/merged", ".merge(/v1/merged)", &merge_hits),
        (
            "/v1/fallback-probe",
            ".fallback() on /v1/fallback-probe",
            &fallback_hits,
        ),
        ("/v1", ".fallback() on /v1", &fallback_hits),
    ];

    for (path, label, counter) in unlisted_targets {
        // Authentication runs before route lookup so unlisted /v1 paths return 401 without a
        // credential rather than disclosing route inventory with 404.
        let unauth = http.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "{label} was reached on unauthenticated request (status {})",
            unauth.status()
        );
        assert_eq!(
            unauth.status(),
            StatusCode::UNAUTHORIZED,
            "unauthenticated GET {path} must return 401"
        );

        let mut statuses = Vec::new();
        for (role_label, token) in credentials {
            let resp = http
                .get(format!("{base}{path}"))
                .bearer_auth(token)
                .send()
                .await
                .unwrap();
            statuses.push((role_label, resp.status()));
        }
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "{label} was reached on authenticated requests (statuses: {statuses:?})"
        );
        for (role_label, status) in statuses {
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "authenticated {role_label} GET {path} must be denied with 404"
            );
        }
    }

    // Positive controls on the same extended service: /health stays open and listed /v1 routes work.
    assert_eq!(
        http.get(format!("{base}/health")).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        http.get(format!("{base}/v1/capacity"))
            .bearer_auth(client_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    handle.abort();
}

/// Tripwire on exemptions to the `clippy::disallowed_methods` single-assembly-boundary lint.
///
/// The guarantee itself is the compiler-resolved Clippy lint in `crates/fleet-sched/clippy.toml`
/// enforced by `scripts/verify.sh` (`cargo clippy --workspace --all-targets -- -D warnings`).
/// This test pins every `#[allow(...)]` and `#[expect(...)]` exemption targeting
/// `disallowed_methods` (or `disallowed_types`) across `crates/fleet-sched` to a hand-written
/// literal list of `(file, enclosing item)` pairs so a new exemption cannot slip in silently.
#[test]
fn disallowed_methods_exemptions_match_pinned_allow_list() {
    let expected: Vec<(&str, &str)> = vec![
        ("src/service/mod.rs", "PreparedService::protect"),
        ("src/service/mod.rs", "serve_on"),
        ("src/service/registry.rs", "ServiceRouter::into_axum_router"),
        ("src/service/tests.rs", "attached_methods_match_the_route_table"),
        (
            "src/service/tests.rs",
            "default_deny_blocks_unlisted_v1_handlers_regardless_of_registration",
        ),
        ("tests/http_safety.rs", "client_hides_token_in_typed_error"),
        ("tests/http_safety.rs", "client_hides_untyped_error_body"),
        ("tests/http_safety.rs", "client_ignores_proxy_environment"),
        ("tests/http_safety.rs", "client_rejects_redirects"),
        ("tests/http_safety.rs", "serve"),
    ];

    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut rs_files = Vec::new();
    for subdir in ["src", "tests", "examples"] {
        let dir = crate_root.join(subdir);
        if dir.is_dir() {
            collect_rs_files(&dir, &mut rs_files);
        }
    }
    rs_files.sort();
    assert!(!rs_files.is_empty(), "expected Rust source files under fleet-sched");

    let mut actual: Vec<(String, String)> = Vec::new();
    for path in rs_files {
        let rel = path
            .strip_prefix(crate_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let source = std::fs::read_to_string(&path).unwrap();
        for enclosing in find_disallowed_lint_exemptions(&source) {
            actual.push((rel.clone(), enclosing));
        }
    }
    actual.sort();

    let expected_owned: Vec<(String, String)> = expected
        .into_iter()
        .map(|(file, item)| (file.to_owned(), item.to_owned()))
        .collect();
    assert_eq!(
        actual, expected_owned,
        "clippy::disallowed_methods exemptions in fleet-sched drifted from the pinned allow-list"
    );
}

#[test]
fn a_lint_group_that_holds_the_boundary_lint_counts_as_an_exemption() {
    for lint in ["clippy::disallowed_methods", "clippy::style", "clippy::all", "warnings"] {
        for source in [
            format!("#[allow({lint})]\nfn hidden() {{}}"),
            format!("#[expect({lint}, reason = \"x\")]\nfn hidden() {{}}"),
            format!("#[cfg_attr(all(), allow({lint}))]\nfn hidden() {{}}"),
        ] {
            assert_eq!(find_disallowed_lint_exemptions(&source), ["hidden"], "{source}");
        }
    }
    for source in [
        "#[allow(dead_code)]\nfn open() {}",
        "#[cfg(all(unix, test))]\nfn open() {}",
    ] {
        assert!(find_disallowed_lint_exemptions(source).is_empty(), "{source}");
    }
}

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Punct(char),
    Str,
}

fn tokenize_rust(source: &str) -> Vec<Tok> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut tokens = Vec::new();

    while i < len {
        let b = bytes[i];
        // Line comment.
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment (supports nesting).
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1_usize;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#.
        if (b == b'r' || ((b == b'b' || b == b'c') && i + 1 < len && bytes[i + 1] == b'r'))
            && let Some(end) = scan_raw_string(bytes, i)
        {
            tokens.push(Tok::Str);
            i = end;
            continue;
        }
        // Normal / byte / c string literal.
        if b == b'"' || ((b == b'b' || b == b'c') && i + 1 < len && bytes[i + 1] == b'"') {
            i += if b == b'"' { 1 } else { 2 };
            while i < len {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            tokens.push(Tok::Str);
            continue;
        }
        // Character literal or lifetime: skip char literal `'x'` / `'\n'` / `b'x'`.
        if b == b'\'' || (b == b'b' && i + 1 < len && bytes[i + 1] == b'\'') {
            let start = if b == b'\'' { i } else { i + 1 };
            if let Some(end) = scan_char_literal(bytes, start) {
                i = end;
                continue;
            }
        }
        // Identifier.
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(Tok::Ident(source[start..i].to_owned()));
            continue;
        }
        // Punctuation we care about.
        if matches!(b, b'#' | b'!' | b'[' | b']' | b'{' | b'}' | b'(' | b')' | b';' | b':') {
            tokens.push(Tok::Punct(char::from(b)));
        }
        i += 1;
    }
    tokens
}

fn scan_raw_string(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    if matches!(bytes.get(i), Some(b'b' | b'c')) {
        i += 1;
    }
    if bytes.get(i) != Some(&b'r') {
        return None;
    }
    i += 1;
    let mut hashes = 0_usize;
    while bytes.get(i) == Some(&b'#') {
        hashes += 1;
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut matched = 0;
            while matched < hashes && bytes.get(i + 1 + matched) == Some(&b'#') {
                matched += 1;
            }
            if matched == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    Some(bytes.len())
}

fn scan_char_literal(bytes: &[u8], quote_idx: usize) -> Option<usize> {
    let len = bytes.len();
    if quote_idx + 2 >= len {
        return None;
    }
    if bytes[quote_idx + 1] == b'\\' {
        let mut i = quote_idx + 2;
        while i < len && bytes[i] != b'\'' && bytes[i] != b'\n' {
            i += 1;
        }
        if i < len && bytes[i] == b'\'' {
            return Some(i + 1);
        }
        return None;
    }
    if bytes[quote_idx + 2] == b'\'' {
        return Some(quote_idx + 3);
    }
    None
}

fn find_disallowed_lint_exemptions(source: &str) -> Vec<String> {
    let tokens = tokenize_rust(source);
    let mut results = Vec::new();
    // Each entry corresponds to an open `{` brace; `Some(label)` if that brace opened a named
    // `mod`, `impl`, or `fn` scope, `None` for any inner block.
    let mut brace_scopes: Vec<Option<String>> = Vec::new();
    let mut pending_scope: Option<String> = None;
    let mut i = 0;

    while i < tokens.len() {
        // Detect attribute: `#[ ... ]` or `#![ ... ]`.
        if tokens[i] == Tok::Punct('#') {
            let (is_inner, bracket_start) =
                if tokens.get(i + 1) == Some(&Tok::Punct('!')) && tokens.get(i + 2) == Some(&Tok::Punct('[')) {
                    (true, i + 2)
                } else if tokens.get(i + 1) == Some(&Tok::Punct('[')) {
                    (false, i + 1)
                } else {
                    i += 1;
                    continue;
                };

            let Some(bracket_end) = matching_bracket(&tokens, bracket_start, '[', ']') else {
                break;
            };
            let attr_tokens = &tokens[bracket_start + 1..bracket_end];
            if attr_exempts_disallowed_lint(attr_tokens) {
                let enclosing = if is_inner {
                    current_scope_name(&brace_scopes).unwrap_or_else(|| "<module>".to_owned())
                } else {
                    match current_scope_name(&brace_scopes) {
                        // Inside a function body: attribute applies to a statement/expression
                        // inside that function.
                        Some(scope) if inside_fn(&brace_scopes) => scope,
                        // At module or impl level: attribute applies to the immediately following
                        // item (skipping sibling attributes, visibility, and qualifiers).
                        parent => {
                            let item =
                                next_item_name(&tokens, bracket_end + 1).unwrap_or_else(|| "<unknown>".to_owned());
                            match parent {
                                Some(prefix) => format!("{prefix}::{item}"),
                                None => item,
                            }
                        }
                    }
                };
                results.push(enclosing);
            }
            i = bracket_end + 1;
            continue;
        }

        // Track `fn <name>`, `impl ... <Type>`, and `mod <name>` headers before their opening `{`.
        if let Tok::Ident(word) = &tokens[i] {
            match word.as_str() {
                "fn" => {
                    if let Some(Tok::Ident(name)) = tokens.get(i + 1) {
                        pending_scope = Some(format!("fn:{name}"));
                    }
                }
                "mod" => {
                    if let Some(Tok::Ident(name)) = tokens.get(i + 1) {
                        pending_scope = Some(format!("mod:{name}"));
                    }
                }
                "impl" => {
                    if let Some(target) = impl_target_name(&tokens, i + 1) {
                        pending_scope = Some(format!("impl:{target}"));
                    }
                }
                _ => {}
            }
        }

        match tokens[i] {
            Tok::Punct('{') => {
                brace_scopes.push(pending_scope.take());
            }
            Tok::Punct('}') => {
                brace_scopes.pop();
                pending_scope = None;
            }
            Tok::Punct(';') => {
                pending_scope = None;
            }
            _ => {}
        }
        i += 1;
    }

    results
}

fn matching_bracket(tokens: &[Tok], open_idx: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0_usize;
    for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
        if *tok == Tok::Punct(open) {
            depth += 1;
        } else if *tok == Tok::Punct(close) {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

/// The two lints, and every group that holds them: `warnings`, and Clippy's `style`, `all`, and
/// `default`.
const EXEMPTING_LINTS: [&str; 6] = [
    "disallowed_methods",
    "disallowed_types",
    "style",
    "all",
    "default",
    "warnings",
];

/// Looks only inside the parentheses of an `allow` or `expect`, so a `cfg` predicate such as
/// `all(unix)` is not taken for a lint group.
fn attr_exempts_disallowed_lint(attr_tokens: &[Tok]) -> bool {
    attr_tokens.iter().enumerate().any(|(at, tok)| {
        matches!(tok, Tok::Ident(id) if id == "allow" || id == "expect")
            && matching_bracket(attr_tokens, at + 1, '(', ')').is_some_and(|end| {
                attr_tokens[at + 1..end]
                    .iter()
                    .any(|tok| matches!(tok, Tok::Ident(id) if EXEMPTING_LINTS.contains(&id.as_str())))
            })
    })
}

fn inside_fn(brace_scopes: &[Option<String>]) -> bool {
    brace_scopes.iter().flatten().any(|label| label.starts_with("fn:"))
}

fn current_scope_name(brace_scopes: &[Option<String>]) -> Option<String> {
    let parts: Vec<&str> = brace_scopes
        .iter()
        .flatten()
        .map(|label| label.split_once(':').map_or(label.as_str(), |(_, name)| name))
        .collect();
    if parts.is_empty() { None } else { Some(parts.join("::")) }
}

fn impl_target_name(tokens: &[Tok], start: usize) -> Option<String> {
    let mut i = start;
    let mut last_ident: Option<String> = None;
    let mut seen_for = false;
    while i < tokens.len() {
        match &tokens[i] {
            Tok::Punct('{') | Tok::Punct(';') => break,
            Tok::Ident(word) if word == "where" => break,
            Tok::Ident(word) if word == "for" => {
                seen_for = true;
                last_ident = None;
            }
            Tok::Ident(word) if seen_for || last_ident.is_none() => {
                last_ident = Some(word.clone());
            }
            _ => {}
        }
        i += 1;
    }
    last_ident
}

fn next_item_name(tokens: &[Tok], mut i: usize) -> Option<String> {
    while i < tokens.len() {
        // Skip stacked outer attributes `#[...]`.
        if tokens[i] == Tok::Punct('#') && tokens.get(i + 1) == Some(&Tok::Punct('[')) {
            let end = matching_bracket(tokens, i + 1, '[', ']')?;
            i = end + 1;
            continue;
        }
        match &tokens[i] {
            Tok::Ident(word) if word == "pub" => {
                i += 1;
                if tokens.get(i) == Some(&Tok::Punct('(')) {
                    i = matching_bracket(tokens, i, '(', ')')? + 1;
                }
            }
            Tok::Ident(word) if matches!(word.as_str(), "async" | "unsafe" | "const" | "default" | "extern") => {
                i += 1;
                if word == "extern" && matches!(tokens.get(i), Some(Tok::Str)) {
                    i += 1;
                }
            }
            Tok::Ident(word)
                if matches!(
                    word.as_str(),
                    "fn" | "mod" | "struct" | "enum" | "trait" | "type" | "static"
                ) =>
            {
                if let Some(Tok::Ident(name)) = tokens.get(i + 1) {
                    return Some(name.clone());
                }
                return Some(word.clone());
            }
            Tok::Ident(word) if word == "impl" => {
                return impl_target_name(tokens, i + 1).map(|target| format!("impl {target}"));
            }
            _ => return None,
        }
    }
    None
}
