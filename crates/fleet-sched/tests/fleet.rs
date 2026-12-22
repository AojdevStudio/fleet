//! The real service and two real workers on localhost, driven through the `fleet` command.
//!
//! Everything runs from temporary folders, with a temporary Git repository as the remote. The
//! two workers report this machine's real readings. Their configured core count is large, and
//! each job reserves 400 cores, so exactly two jobs fit on each machine whatever else this
//! machine is doing.
//!
//! One test runs the phases in order, because they share the service and the workers:
//!
//! 1. A job from a dirty working tree runs on that exact tree, and its artifact comes back with
//!    a matching hash.
//! 2. The same idempotency key twice gives one job.
//! 3. A burst of submits never runs more at once than a machine's capacity allows. The rest
//!    queue, then start.
//! 4. A child that detaches keeps the reservation until it exits, and the artifact it writes
//!    late comes back.
//! 5. Restarting the service with jobs queued and running loses none.
//! 6. Stopping a worker mid-job gets an `Idempotent` job queued again and finished on the other
//!    machine, and moves an `AtMostOnce` job to `NeedsConfirmation`.
//!
//! The other tests each start their own service and workers, most with short leases, and each
//! checks one promise the design makes when a link or a process breaks.

#![expect(clippy::unwrap_used, reason = "a test fails loudly on a broken fixture")]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

const FLEET: &str = env!("CARGO_BIN_EXE_fleet");

/// The processes the test started. Dropping it stops them.
struct Fleet {
    root: tempfile::TempDir,
    port: u16,
    service: Option<Child>,
    workers: BTreeMap<&'static str, Child>,
}

impl Drop for Fleet {
    fn drop(&mut self) {
        for child in self.service.iter_mut().chain(self.workers.values_mut()) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Fleet {
    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn server(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn start_service(&mut self) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path("service.log"))
            .unwrap();
        let child = Command::new(FLEET)
            .args(["serve", "--config"])
            .arg(self.path("service.toml"))
            .env("FLEET_LOG", "info")
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        self.service = Some(child);
        wait_until("the service to listen", Duration::from_secs(10), || {
            std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok()
        });
    }

    fn stop_service(&mut self) {
        let mut child = self.service.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }

    fn start_worker(&mut self, machine: &'static str) {
        let server = self.server();
        self.start_worker_via(machine, &server);
    }

    /// Starts a worker that reaches the service at `server`.
    fn start_worker_via(&mut self, machine: &'static str, server: &str) {
        self.start_worker_with(machine, server, &[]);
    }

    /// Starts a worker that reaches the service at `server`, with more `variables` set.
    fn start_worker_with(&mut self, machine: &'static str, server: &str, variables: &[(&str, &str)]) {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path(&format!("worker-{machine}.log")))
            .unwrap();
        let token_file = self.path(&format!("worker-{machine}.token"));
        let token_value = format!("worker-{machine}-token");
        // A relative data folder, as a person would type it. Git runs in other folders, so the
        // worker must make it absolute.
        let child = Command::new(FLEET)
            .current_dir(self.root.path())
            .args(["worker", "--machine", machine, "--data", &format!("worker-{machine}")])
            .args(["--server", server, "--token-file"])
            .arg(&token_file)
            .env("FLEET_LOG", "info")
            // The variables a person may start a worker with instead of the flags.
            .env("FLEET_TOKEN", &token_value)
            .env("FLEET_TOKEN_FILE", &token_file)
            .env("FLEET_SERVER", server)
            .env("FLEET_WORKER_DATA", self.path(&format!("worker-{machine}")))
            .envs(variables.iter().copied())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        self.workers.insert(machine, child);
    }

    fn wait_ready(&self, machines: &[&str]) {
        wait_until("the machines to be ready", Duration::from_secs(20), || {
            self.json(&["capacity"])
                .as_array()
                .unwrap()
                .iter()
                .filter(|machine| machines.contains(&machine["machine"].as_str().unwrap()))
                .all(|machine| machine["ready"] == Value::Bool(true))
        });
    }

    /// The attempt a job runs as, once it runs.
    fn running_attempt(&self, job: u64) -> String {
        wait_until("the job to run", Duration::from_secs(10), || {
            state(&self.status(job)) == "running"
        });
        self.status(job)["attempt"].as_str().unwrap().to_owned()
    }

    /// Stops a worker as a crash would: no chance to clean up.
    fn kill_worker(&mut self, machine: &'static str) {
        let mut child = self.workers.remove(machine).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// Runs `fleet <args>` in `folder` with the default client token.
    fn fleet(&self, folder: &Path, args: &[&str]) -> Output {
        self.fleet_with_token("token", folder, args)
    }

    /// Runs `fleet <args>` in `folder` using the named token file in the test root.
    fn fleet_with_token(&self, token_name: &str, folder: &Path, args: &[&str]) -> Output {
        Command::new(FLEET)
            .current_dir(folder)
            .args(["--server", &self.server(), "--token-file"])
            .arg(self.path(token_name))
            .args(args)
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("NO_PROXY", "*")
            .output()
            .unwrap()
    }

    /// Runs a `fleet` command with the given token file that must succeed and returns its JSON.
    fn json_with_token(&self, token_name: &str, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.insert(1, "--json");
        let output = self.fleet_with_token(token_name, self.root.path(), &args);
        assert!(
            output.status.success(),
            "fleet {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// Runs a `fleet` command that must succeed and returns its standard output as JSON.
    fn json(&self, args: &[&str]) -> Value {
        self.json_with_token("token", args)
    }

    fn submit(&self, args: &[&str]) -> u64 {
        let mut full = vec!["submit", "--trust", "trusted"];
        full.extend_from_slice(args);
        self.json(&full)["job"].as_u64().unwrap()
    }

    fn status(&self, job: u64) -> Value {
        self.json(&["status", &job.to_string()])
    }

    /// Waits for a job to settle and returns `fleet wait`'s exit code and the view.
    fn wait(&self, job: u64) -> (i32, Value) {
        let output = self.fleet(
            self.root.path(),
            &["wait", &job.to_string(), "--timeout", "60", "--json"],
        );
        let view: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        (output.status.code().unwrap(), view)
    }

    /// Waits until a job has ended for good and returns its exit code and view. Unlike
    /// `fleet wait`, it does not stop at `NeedsConfirmation`.
    fn wait_done(&self, job: u64) -> (i64, Value) {
        wait_until("the job to end", Duration::from_secs(30), || {
            self.status(job)["done"] == Value::Bool(true)
        });
        let view = self.status(job);
        (view["exit_code"].as_i64().unwrap(), view)
    }

    /// `GET /v1{path}` straight to the service with `bearer`. Returns the status and JSON body.
    fn get_with_token(&self, path: &str, bearer: &str) -> (u16, Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(
            stream,
            "GET /v1{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {bearer}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    /// `GET /v1{path}` straight to the service using the client token.
    fn get(&self, path: &str) -> (u16, Value) {
        self.get_with_token(path, "test-token")
    }

    /// The stop orders a worker on `machine` would get now.
    fn stop_orders(&self, machine: &str) -> Vec<String> {
        let (status, orders) = self.get_with_token(
            &format!("/workers/{machine}/orders?wait_ms=0"),
            &format!("worker-{machine}-token"),
        );
        assert_eq!(status, 200, "{orders}");
        orders["stop"]
            .as_array()
            .unwrap()
            .iter()
            .map(|attempt| attempt.as_str().unwrap().to_owned())
            .collect()
    }

    fn reservations(&self) -> BTreeMap<String, Vec<String>> {
        self.json(&["capacity"])
            .as_array()
            .unwrap()
            .iter()
            .map(|machine| {
                let attempts = machine["reservations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|attempt| attempt.as_str().unwrap().to_owned())
                    .collect();
                (machine["machine"].as_str().unwrap().to_owned(), attempts)
            })
            .collect()
    }
}

/// A TCP relay between a worker and the service, as a slow network. Once armed, it holds back
/// the service's answer to the next request that names `route`, for the armed time.
struct SlowAnswer {
    port: u16,
    delay_ms: Arc<AtomicU64>,
}

impl SlowAnswer {
    fn start(service: u16, route: &'static str) -> SlowAnswer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let delay_ms = Arc::new(AtomicU64::new(0));
        let armed = Arc::clone(&delay_ms);
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                // A stopped service drops this connection, as it would without the relay.
                let Ok(server) = TcpStream::connect(("127.0.0.1", service)) else {
                    continue;
                };
                // The delay for the answer to the request just sent on this connection.
                let hold = Arc::new(AtomicU64::new(0));
                let (mut from_client, mut to_server) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                let (armed, held) = (Arc::clone(&armed), Arc::clone(&hold));
                std::thread::spawn(move || {
                    let mut buffer = vec![0_u8; 64 * 1024];
                    while let Ok(read @ 1..) = from_client.read(&mut buffer) {
                        let chunk = &buffer[..read];
                        let needle = route.as_bytes();
                        if chunk.windows(needle.len()).any(|part| part == needle) {
                            held.store(armed.swap(0, Ordering::SeqCst), Ordering::SeqCst);
                        }
                        if to_server.write_all(chunk).is_err() {
                            break;
                        }
                    }
                    let _ = to_server.shutdown(Shutdown::Write);
                });
                let (mut from_server, mut to_client) = (server, client);
                std::thread::spawn(move || {
                    let mut buffer = vec![0_u8; 64 * 1024];
                    while let Ok(read @ 1..) = from_server.read(&mut buffer) {
                        std::thread::sleep(Duration::from_millis(hold.swap(0, Ordering::SeqCst)));
                        if to_client.write_all(&buffer[..read]).is_err() {
                            break;
                        }
                    }
                    let _ = to_client.shutdown(Shutdown::Write);
                });
            }
        });
        SlowAnswer { port, delay_ms }
    }

    fn server(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Holds back the answer to the next such request for `delay`.
    fn arm(&self, delay: Duration) {
        self.delay_ms
            .store(u64::try_from(delay.as_millis()).unwrap(), Ordering::SeqCst);
    }
}

fn state(view: &Value) -> &str {
    match &view["state"] {
        Value::String(name) => name,
        Value::Object(map) => map.keys().next().unwrap(),
        _ => "",
    }
}

fn wait_until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn git(folder: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(folder)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The main test's timing: leases long enough that a busy machine never loses one.
const STEADY: &str = "
stale_after_ms = 2000
lease_ms = 4000
requeue_margin_ms = 1000
start_within_ms = 20000
aging_interval_ms = 60000
hold_after_ms = 600000
near_best_percent = 20
tick_ms = 200
observe_every_ms = 300
heartbeat_every_ms = 500
";

/// Short leases, so a test can make one run out in about a second.
const QUICK: &str = "
stale_after_ms = 1000
lease_ms = 1500
requeue_margin_ms = 3000
start_within_ms = 20000
aging_interval_ms = 60000
hold_after_ms = 600000
near_best_percent = 20
tick_ms = 100
observe_every_ms = 200
heartbeat_every_ms = 300
";

/// The service and both workers, with the main test's timing.
fn setup() -> Fleet {
    let mut fleet = configure(STEADY);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.start_worker("b");
    fleet.wait_ready(&["a", "b"]);
    fleet
}

/// Writes the token, the classes and the service's configuration with `policy`. Starts nothing.
fn configure(policy: &str) -> Fleet {
    let root = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let os = if cfg!(target_os = "macos") { "macos" } else { "linux" };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86-64"
    };
    std::fs::write(root.path().join("token"), "test-token\n").unwrap();
    std::fs::write(root.path().join("worker-a.token"), "worker-a-token\n").unwrap();
    std::fs::write(root.path().join("worker-b.token"), "worker-b-token\n").unwrap();
    std::fs::write(root.path().join("operator.token"), "operator-token\n").unwrap();
    let probe_env = root.path().join("probe-env");
    std::fs::write(
        root.path().join("classes.toml"),
        format!(
            r#"
[work]
cpu = 400
memory_mib = 64
retry = "idempotent"
baseline_s = 1.0

[pinned]
cpu = 400
memory_mib = 64
capabilities = ["slot-a"]
retry = "at-most-once"
baseline_s = 1.0

[probed]
cpu = 400
memory_mib = 64
retry = "idempotent"
baseline_s = 1.0
probe = ["sh", "-c", "env > {}"]
"#,
            probe_env.display()
        ),
    )
    .unwrap();
    // Machine a is twice as fast, so it is chosen whenever it has room. Only a offers slot-a.
    let machine = |id: &str, speed: f64, capabilities: &str| {
        format!(
            r#"
[[machines]]
id = "{id}"
os = "{os}"
arch = "{arch}"
trust = "trusted"
cores = 1000
load_knee = 1000
swap_limit_mib = 100000000
work_volume = "/"
capabilities = [{capabilities}]
speed = {speed}
link_mib_per_s = 100
"#
        )
    };
    std::fs::write(
        root.path().join("service.toml"),
        format!(
            r#"
listen = "127.0.0.1:{port}"
data = "service-data"
token_file = "token"
classes = "classes.toml"

[[credentials]]
name = "worker-a"
role = "worker"
machine = "a"
token_file = "worker-a.token"

[[credentials]]
name = "worker-b"
role = "worker"
machine = "b"
token_file = "worker-b.token"

[[credentials]]
name = "ops-test"
role = "operator"
token_file = "operator.token"

[policy]{policy}{}{}"#,
            machine("a", 2.0, "\"slot-a\""),
            machine("b", 1.0, "")
        ),
    )
    .unwrap();
    Fleet {
        root,
        port,
        service: None,
        workers: BTreeMap::new(),
    }
}

#[test]
fn the_fleet_schedules_runs_and_recovers() {
    let mut fleet = setup();

    // 1. A dirty working tree: an unpushed commit, a changed file and an untracked file.
    let remote = fleet.path("remote.git");
    let work = fleet.path("work");
    git(
        fleet.root.path(),
        &["init", "-q", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(fleet.root.path(), &["init", "-q", "-b", "main", work.to_str().unwrap()]);
    std::fs::write(work.join("a.txt"), "committed\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "first"]);
    git(&work, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&work, &["push", "-q", "origin", "main"]);
    std::fs::write(work.join("c.txt"), "local\n").unwrap();
    git(&work, &["add", "c.txt"]);
    git(&work, &["commit", "-q", "-m", "local"]);
    std::fs::write(work.join("a.txt"), "changed\n").unwrap();
    std::fs::write(work.join("b.txt"), "untracked\n").unwrap();
    let out = fleet.path("artifacts");
    let output = fleet.fleet(
        &work,
        &[
            "run",
            "--trust",
            "trusted",
            "--class",
            "work",
            "--artifact",
            "out.txt",
            "--out",
            out.to_str().unwrap(),
            "--json",
            "--",
            "sh",
            "-c",
            "cat a.txt b.txt c.txt > out.txt && chmod +x out.txt",
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let job = report["job"]["id"].as_u64().unwrap();
    let returned_path = out.join(job.to_string()).join("out.txt");
    let returned = std::fs::read(&returned_path).unwrap();
    assert_eq!(returned, b"changed\nuntracked\nlocal\n");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&returned_path).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "an executable artifact comes back executable");
    }
    let recorded = report["artifacts"]["files"][0]["sha256"].as_str().unwrap();
    let digest = {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(&returned))
    };
    assert_eq!(recorded, digest);

    // 2. One key, one job.
    let first = fleet.submit(&["--no-source", "--class", "work", "--key", "same-key", "--", "true"]);
    let second = fleet.submit(&["--no-source", "--class", "work", "--key", "same-key", "--", "true"]);
    assert_eq!(first, second);
    assert_eq!(fleet.wait(first).0, 0);

    // 3. A burst of six submits. Two fit on each machine, so two must queue.
    let running = fleet.path("running");
    std::fs::create_dir_all(&running).unwrap();
    let script = format!(
        "mkdir -p {r}/$FLEET_MACHINE && touch {r}/$FLEET_MACHINE/$FLEET_ATTEMPT && ls {r}/$FLEET_MACHINE | wc -l >> {r}/counts-$FLEET_MACHINE && sleep 2 && rm {r}/$FLEET_MACHINE/$FLEET_ATTEMPT",
        r = running.display()
    );
    let burst: Vec<u64> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..6)
            .map(|_| scope.spawn(|| fleet.submit(&["--no-source", "--class", "work", "--", "sh", "-c", &script])))
            .collect();
        handles.into_iter().map(|handle| handle.join().unwrap()).collect()
    });
    wait_until("the burst to be placed", Duration::from_secs(5), || {
        burst
            .iter()
            .filter(|job| state(&fleet.status(**job)) == "running")
            .count()
            == 4
    });
    let queued: Vec<Value> = burst
        .iter()
        .map(|job| fleet.status(*job))
        .filter(|view| state(view) == "queued")
        .collect();
    assert_eq!(queued.len(), 2);
    for view in &queued {
        let summary = view["summary"].as_str().unwrap();
        assert!(summary.contains("are free after reservations"), "{summary}");
    }
    for job in &burst {
        assert_eq!(fleet.wait(*job).0, 0);
    }
    for machine in ["a", "b"] {
        let counts = std::fs::read_to_string(running.join(format!("counts-{machine}"))).unwrap();
        let most = counts
            .lines()
            .map(|line| line.trim().parse::<u32>().unwrap())
            .max()
            .unwrap();
        assert!(most <= 2, "machine {machine} ran {most} burst jobs at once");
    }

    // 4. A child that detaches: it forks twice, starts a new session, leaves the job folder and
    //    closes its output. It writes its artifact three seconds after the parent command exits.
    //    The worker now waits for drain and cleanup before reporting Finished, so we check that
    //    the reservation stays held after the parent exits while the detached child still runs.
    let parent_done = fleet.path("parent-done");
    let detach = format!(
        "use POSIX; use Cwd; my $d = getcwd(); if (fork) {{ open my $p, q{{>}}, q{{{}}}; close $p; exit 0; }} POSIX::setsid(); exit 0 if fork; chdir q{{/}}; close STDIN; close STDOUT; close STDERR; sleep 3; open my $f, q{{>}}, qq{{$d/late.txt}}; print $f qq{{late\\n}}; close $f;",
        parent_done.display()
    );
    let job = fleet.submit(&[
        "--no-source",
        "--class",
        "work",
        "--artifact",
        "late.txt",
        "--",
        "perl",
        "-e",
        &detach,
    ]);
    let attempt = fleet.running_attempt(job);
    wait_until("the parent process to exit", Duration::from_secs(10), || {
        parent_done.exists()
    });
    // Several observations arrive in this second. The detached child sleeps three.
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        fleet.reservations().values().flatten().any(|held| *held == attempt),
        "the reservation ended while the detached child still ran"
    );
    let (code, view) = fleet.wait(job);
    assert_eq!(code, 0);
    assert_eq!(
        view["attempt"],
        attempt.as_str(),
        "the drained attempt is not the one that counted"
    );
    let saved = fleet.path("late");
    let output = fleet.fleet(
        fleet.root.path(),
        &["artifacts", &job.to_string(), "--out", saved.to_str().unwrap()],
    );
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        std::fs::read_to_string(saved.join(job.to_string()).join("late.txt")).unwrap(),
        "late\n"
    );
    wait_until(
        "the detached child's reservation to end",
        Duration::from_secs(5),
        || !fleet.reservations().values().flatten().any(|held| *held == attempt),
    );

    // 5. Restart the service with jobs queued and running.
    let restart: Vec<u64> = (0..6)
        .map(|_| fleet.submit(&["--no-source", "--class", "work", "--", "sleep", "2"]))
        .collect();
    wait_until("four restart jobs to run", Duration::from_secs(5), || {
        restart
            .iter()
            .filter(|job| state(&fleet.status(**job)) == "running")
            .count()
            == 4
    });
    let before = fleet.json(&["jobs", "--all"]).as_array().unwrap().len();
    fleet.stop_service();
    fleet.start_service();
    assert_eq!(fleet.json(&["jobs", "--all"]).as_array().unwrap().len(), before);
    for job in &restart {
        assert_eq!(fleet.wait(*job).0, 0, "job {job} after the restart");
    }

    // 6. Stop worker a while it runs an AtMostOnce job and an Idempotent job. A finished job
    //    holds its reservation until the next observation, so start from an empty fleet.
    wait_until("every reservation to end", Duration::from_secs(10), || {
        fleet.reservations().values().all(Vec::is_empty)
    });
    let once = fleet.submit(&["--no-source", "--class", "pinned", "--", "sleep", "6"]);
    let twice = fleet.submit(&["--no-source", "--class", "work", "--", "sleep", "6"]);
    let start = Instant::now();
    loop {
        let views = [fleet.status(once), fleet.status(twice)];
        if views
            .iter()
            .all(|view| state(view) == "running" && view["machine"] == "a")
        {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "both jobs should run on a: {} / {}",
            views[0]["summary"],
            views[1]["summary"]
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    fleet.kill_worker("a");
    let (code, view) = fleet.wait(twice);
    assert_eq!(code, 0, "{view}");
    assert_eq!(view["machine"], "b");
    assert_eq!(view["attempt"].as_str().unwrap(), format!("{twice}.2"));
    let explained = fleet.json(&["explain", &twice.to_string()]);
    let lines: Vec<&str> = explained["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap())
        .collect();
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("a: excluded. Its newest observation is")),
        "{lines:?}"
    );
    assert_eq!(explained["replay_matches"], Value::Bool(true));
    let (code, view) = fleet.wait(once);
    assert_eq!(code, 76, "{view}");
    assert_eq!(state(&view), "needs-confirmation");
    let resolved = fleet.json_with_token("operator.token", &["resolve", &once.to_string(), "--ran"]);
    assert_eq!(state(&resolved), "ran-no-result");
    let audit = std::fs::read_to_string(fleet.path("service-data").join("resolutions.jsonl")).unwrap();
    let entry: Value = serde_json::from_str(audit.lines().last().unwrap()).unwrap();
    assert_eq!(
        entry["who"], "ops-test",
        "resolution must record operator credential name"
    );
}

/// The service is down longer than the lease while an `Idempotent` job runs. The worker stops
/// the attempt when its own copy of the lease runs out. That stop is not the job's result: when
/// the service is back, the job runs again.
#[test]
fn a_job_stopped_for_its_lease_runs_again() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let job = fleet.submit(&["--no-source", "--class", "work", "--", "sleep", "3"]);
    fleet.running_attempt(job);
    fleet.stop_service();
    std::thread::sleep(Duration::from_millis(2500));
    fleet.start_service();
    let (code, view) = fleet.wait(job);
    assert_eq!(code, 0, "{view}");
    assert_eq!(view["attempt"].as_str().unwrap(), format!("{job}.2"), "{view}");
}

/// The answer to a start request arrives after the lease it grants has run out. The worker must
/// not run the command then. It reports that the attempt never started, so the `AtMostOnce` job,
/// which needs confirmation by then, is queued again and runs exactly once.
#[test]
fn a_late_start_answer_never_starts_the_command() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    let relay = SlowAnswer::start(fleet.port, "/started HTTP/1.1");
    fleet.start_worker_via("a", &relay.server());
    fleet.wait_ready(&["a"]);
    let ran = fleet.path("ran");
    std::fs::create_dir_all(&ran).unwrap();
    let script = format!("touch {}/$FLEET_ATTEMPT", ran.display());
    relay.arm(Duration::from_millis(2500));
    let job = fleet.submit(&["--no-source", "--class", "pinned", "--", "sh", "-c", &script]);
    let (code, view) = fleet.wait_done(job);
    assert!(
        !ran.join(format!("{job}.1")).exists(),
        "attempt {job}.1 ran after its lease had run out: {view}"
    );
    assert_eq!(code, 0, "{view}");
    assert_eq!(view["attempt"].as_str().unwrap(), format!("{job}.2"), "{view}");
}

/// Stop orders come from the scheduler's state, so neither a lost answer nor a restart of the
/// service loses one. A cancelled `AtMostOnce` job waits for confirmation on a machine whose
/// worker is gone. Its stop order is in every answer until the worker comes back and stops the
/// process the attempt left running.
#[test]
fn stop_orders_survive_a_lost_answer_and_a_restart() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let job = fleet.submit(&["--no-source", "--class", "pinned", "--", "sleep", "60"]);
    let attempt = fleet.running_attempt(job);
    fleet.kill_worker("a");
    wait_until("the job to need confirmation", Duration::from_secs(10), || {
        state(&fleet.status(job)) == "needs-confirmation"
    });
    fleet.json(&["cancel", &job.to_string()]);
    assert_eq!(fleet.stop_orders("a"), [attempt.as_str()]);
    assert_eq!(
        fleet.stop_orders("a"),
        [attempt.as_str()],
        "a second read lost the stop order"
    );
    fleet.stop_service();
    fleet.start_service();
    assert_eq!(
        fleet.stop_orders("a"),
        [attempt.as_str()],
        "the restart lost the stop order"
    );
    fleet.start_worker("a");
    wait_until(
        "the worker to stop what the attempt left",
        Duration::from_secs(15),
        || !fleet.reservations().values().flatten().any(|held| *held == attempt),
    );
}

/// `fleet run` with an artifact, on an `AtMostOnce` job whose worker is lost, exits 76 like
/// `fleet wait`. It does not wait for artifacts that only a person's answer can settle.
#[test]
fn run_with_an_artifact_exits_76_when_the_job_needs_confirmation() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let mut run = Command::new(FLEET)
        .current_dir(fleet.root.path())
        .args(["--server", &fleet.server(), "--token-file"])
        .arg(fleet.path("token"))
        .args([
            "run",
            "--trust",
            "trusted",
            "--no-source",
            "--class",
            "pinned",
            "--artifact",
            "out.txt",
            "--",
            "sleep",
            "20",
        ])
        .env("XDG_CONFIG_HOME", fleet.path("config"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("fleet run to submit", Duration::from_secs(10), || {
        !fleet.json(&["jobs"]).as_array().unwrap().is_empty()
    });
    fleet.running_attempt(1);
    fleet.kill_worker("a");
    let lost = Instant::now();
    let code = loop {
        if let Some(status) = run.try_wait().unwrap() {
            break status.code();
        }
        if lost.elapsed() > Duration::from_secs(10) {
            run.kill().unwrap();
            run.wait().unwrap();
            panic!("fleet run was still waiting 10 s after the worker was lost");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(code, Some(76));
}

/// A job and a class probe never see the variables that carry the worker's token or its own
/// configuration.
#[test]
fn jobs_and_probes_never_see_the_worker_token() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let output = fleet.fleet(
        fleet.root.path(),
        &[
            "run",
            "--trust",
            "trusted",
            "--no-source",
            "--class",
            "probed",
            "--",
            "env",
        ],
    );
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let job = String::from_utf8_lossy(&output.stdout).into_owned();
    let probe = std::fs::read_to_string(fleet.path("probe-env")).unwrap();
    for (who, seen) in [("the job", &job), ("the probe", &probe)] {
        assert!(
            seen.contains("FLEET_ATTEMPT=") || who == "the probe",
            "{who} ran without its tag"
        );
        for name in [
            "FLEET_TOKEN",
            "FLEET_TOKEN_FILE",
            "FLEET_SERVER",
            "FLEET_WORKER_DATA",
            "FLEET_LOG",
        ] {
            let leaked = seen.lines().find(|line| line.starts_with(&format!("{name}=")));
            assert!(leaked.is_none(), "{who} saw {leaked:?}");
        }
        assert!(!seen.contains("worker-a-token"), "{who} saw the token");
    }
}

/// Fleet never stops a process it did not start. A process someone else left in a job's folder
/// may keep the reservation, but cancelling the job does not signal it.
#[test]
fn a_stop_leaves_processes_fleet_did_not_start() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let job = fleet.submit(&["--no-source", "--class", "work", "--", "sleep", "30"]);
    let attempt = fleet.running_attempt(job);
    let mut stranger = Command::new("sleep")
        .arg("30")
        .current_dir(fleet.path("worker-a").join("jobs").join(&attempt))
        .env_remove("FLEET_ATTEMPT")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    fleet.json(&["cancel", &job.to_string()]);
    // A stop sends SIGTERM, then SIGKILL after 5 seconds.
    std::thread::sleep(Duration::from_secs(7));
    let ended = stranger.try_wait().unwrap();
    let _ = stranger.kill();
    stranger.wait().unwrap();
    assert!(ended.is_none(), "Fleet stopped a process it did not start: {ended:?}");
}

/// A job is cancelled while the worker's start request is on its way back. The worker hears the
/// stop before the answer, so it never starts the command.
#[test]
fn a_stop_during_the_start_request_never_starts_the_command() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    let relay = SlowAnswer::start(fleet.port, "/started HTTP/1.1");
    fleet.start_worker_via("a", &relay.server());
    fleet.wait_ready(&["a"]);
    let ran = fleet.path("ran");
    std::fs::create_dir_all(&ran).unwrap();
    let script = format!("touch {}/$FLEET_ATTEMPT", ran.display());
    relay.arm(Duration::from_millis(1200));
    let job = fleet.submit(&["--no-source", "--class", "work", "--", "sh", "-c", &script]);
    let attempt = fleet.running_attempt(job);
    fleet.json(&["cancel", &job.to_string()]);
    wait_until("the attempt's reservation to end", Duration::from_secs(10), || {
        !fleet.reservations().values().flatten().any(|held| *held == attempt)
    });
    assert!(
        !ran.join(&attempt).exists(),
        "attempt {attempt} ran after it was cancelled"
    );
}

/// The logs of a job come only from that job's own attempts.
#[test]
fn logs_of_a_job_never_come_from_another_job() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let first = fleet.submit(&["--no-source", "--class", "work", "--", "echo", "first"]);
    assert_eq!(fleet.wait(first).0, 0);
    let second = fleet.submit(&["--no-source", "--class", "work", "--", "true"]);
    assert_eq!(fleet.wait(second).0, 0);
    let (status, answer) = fleet.get(&format!("/jobs/{second}/logs?attempt={first}.1"));
    assert_eq!(status, 404, "job {second} served the log of job {first}: {answer}");
}

#[test]
fn client_keeps_broker_error_sentence() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    let output = fleet.fleet(fleet.root.path(), &["status", "1"]);
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "The service answered 404 Not Found. There is no job 1.\n"
    );
}

/// The audit file holds only statements the scheduler accepted.
#[test]
fn a_refused_resolve_leaves_no_audit_line() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let job = fleet.submit(&["--no-source", "--class", "work", "--", "true"]);
    assert_eq!(fleet.wait(job).0, 0);
    let refused = fleet.fleet_with_token(
        "operator.token",
        fleet.root.path(),
        &["resolve", &job.to_string(), "--ran"],
    );
    assert!(!refused.status.success(), "a finished job took a resolve");
    let audit = std::fs::read_to_string(fleet.path("service-data").join("resolutions.jsonl")).unwrap_or_default();
    assert_eq!(audit, "", "the audit file recorded a statement the scheduler refused");
}

/// An artifact path names something inside the job's folder, never the folder itself.
#[test]
fn an_artifact_path_must_name_something_inside_the_folder() {
    let mut fleet = configure(QUICK);
    fleet.start_service();
    for path in [".", "./out", "out/./x"] {
        let output = fleet.fleet(
            fleet.root.path(),
            &[
                "submit",
                "--trust",
                "trusted",
                "--no-source",
                "--class",
                "work",
                "--artifact",
                path,
                "--",
                "true",
            ],
        );
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "the service took the artifact path {path}");
        assert!(said.contains("is not allowed"), "{said}");
    }
}

/// A worker that crashed while it checked out an attempt leaves that attempt's folder behind.
/// The worker that takes the attempt next clears the folder and runs the job.
#[test]
fn a_folder_left_by_a_crashed_checkout_is_cleared() {
    let mut fleet = configure(QUICK);
    let remote = fleet.path("remote.git");
    let work = fleet.path("work");
    git(
        fleet.root.path(),
        &["init", "-q", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(fleet.root.path(), &["init", "-q", "-b", "main", work.to_str().unwrap()]);
    std::fs::write(work.join("a.txt"), "committed\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-q", "-m", "first"]);
    git(&work, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&work, &["push", "-q", "origin", "main"]);
    // The first job of a new service is attempt 1.1, and only machine a runs.
    let leftover = fleet.path("worker-a").join("jobs").join("1.1");
    std::fs::create_dir_all(&leftover).unwrap();
    std::fs::write(leftover.join("half-written.txt"), "partial\n").unwrap();
    fleet.start_service();
    fleet.start_worker("a");
    fleet.wait_ready(&["a"]);
    let output = fleet.fleet(
        &work,
        &["run", "--trust", "trusted", "--class", "work", "--", "cat", "a.txt"],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let first = fleet.status(1);
    assert_eq!(state(&first), "succeeded", "{first}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "committed\n");
}

/// B1 & B2 end-to-end: trusted and disposable jobs land only on matching machines, manual-only
/// machines are never chosen automatically, and `fleet submit` without `--trust` is rejected.
#[test]
fn trust_and_manual_placement_govern_real_scheduling() {
    let root = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let os = if cfg!(target_os = "macos") { "macos" } else { "linux" };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86-64"
    };
    std::fs::write(root.path().join("token"), "test-token\n").unwrap();
    for m in ["trusted-auto", "disposable-auto", "trusted-manual"] {
        std::fs::write(
            root.path().join(format!("worker-{m}.token")),
            format!("worker-{m}-token\n"),
        )
        .unwrap();
    }
    std::fs::write(
        root.path().join("classes.toml"),
        r#"
[work]
cpu = 400
memory_mib = 64
retry = "idempotent"
baseline_s = 1.0
"#,
    )
    .unwrap();
    std::fs::write(
        root.path().join("service.toml"),
        format!(
            r#"
listen = "127.0.0.1:{port}"
data = "service-data"
token_file = "token"
classes = "classes.toml"

[[credentials]]
name = "worker-trusted-auto"
role = "worker"
machine = "trusted-auto"
token_file = "worker-trusted-auto.token"

[[credentials]]
name = "worker-disposable-auto"
role = "worker"
machine = "disposable-auto"
token_file = "worker-disposable-auto.token"

[[credentials]]
name = "worker-trusted-manual"
role = "worker"
machine = "trusted-manual"
token_file = "worker-trusted-manual.token"

[policy]{QUICK}

[[machines]]
id = "trusted-auto"
os = "{os}"
arch = "{arch}"
trust = "trusted"
cores = 1000
load_knee = 1000
swap_limit_mib = 100000000
work_volume = "/"
speed = 1.0
link_mib_per_s = 100

[[machines]]
id = "disposable-auto"
os = "{os}"
arch = "{arch}"
trust = "disposable"
cores = 1000
load_knee = 1000
swap_limit_mib = 100000000
work_volume = "/"
speed = 4.0
link_mib_per_s = 100

[[machines]]
id = "trusted-manual"
os = "{os}"
arch = "{arch}"
trust = "trusted"
placement = "manual"
cores = 1000
load_knee = 1000
swap_limit_mib = 100000000
work_volume = "/"
speed = 10.0
link_mib_per_s = 100
"#
        ),
    )
    .unwrap();
    let mut fleet = Fleet {
        root,
        port,
        service: None,
        workers: BTreeMap::new(),
    };
    fleet.start_service();
    fleet.start_worker("trusted-auto");
    fleet.start_worker("disposable-auto");
    fleet.start_worker("trusted-manual");
    fleet.wait_ready(&["trusted-auto", "disposable-auto"]);
    // Wait until trusted-manual has also sent a fresh observation.
    wait_until("trusted-manual to be fresh", Duration::from_secs(10), || {
        fleet
            .json(&["capacity"])
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["machine"] == "trusted-manual")
            .is_some_and(|m| m["fresh"] == Value::Bool(true))
    });

    // CLI refuses submit without --trust.
    let missing = fleet.fleet(
        fleet.root.path(),
        &["submit", "--no-source", "--class", "work", "--", "true"],
    );
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("--trust"),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );

    // Disposable job lands ONLY on disposable-auto even though trusted-manual is faster.
    let disp_job = fleet.json(&[
        "submit",
        "--trust",
        "disposable",
        "--no-source",
        "--class",
        "work",
        "--",
        "true",
    ])["job"]
        .as_u64()
        .unwrap();
    let (code, view) = fleet.wait(disp_job);
    assert_eq!(code, 0);
    assert_eq!(view["machine"], "disposable-auto");
    let explained = fleet.json(&["explain", &disp_job.to_string()]);
    let lines: Vec<&str> = explained["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("trusted-auto") && l.contains("requires disposable")),
        "{lines:?}"
    );

    // Trusted job lands ONLY on trusted-auto, never on disposable-auto (4x faster) or trusted-manual (10x faster).
    let trusted_job = fleet.submit(&["--no-source", "--class", "work", "--", "true"]);
    let (code, view) = fleet.wait(trusted_job);
    assert_eq!(code, 0);
    assert_eq!(view["machine"], "trusted-auto");
    let explained = fleet.json(&["explain", &trusted_job.to_string()]);
    let lines: Vec<&str> = explained["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("trusted-manual") && l.contains("manual placement only")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("disposable-auto") && l.contains("requires trusted")),
        "{lines:?}"
    );
}

/// B3, B4, B5 end-to-end: when a real worker cannot remove its job folder, it reports failed
/// cleanup, which opens a quarantine on that machine, keeps the reservation charged, shows in
/// `capacity` and `explain`, blocks new placements there, survives service restart, and closes
/// only when an operator calls `clear-quarantine`.
#[test]
fn failed_folder_cleanup_quarantines_machine_until_operator_clears_it() {
    let mut fleet = configure(STEADY);
    fleet.start_service();
    fleet.start_worker("a");
    fleet.start_worker("b");
    fleet.wait_ready(&["a", "b"]);

    // Job 1 runs on `a` (faster) and makes a subdirectory read-only so `remove_dir_all` fails.
    let job1 = fleet.submit(&[
        "--no-source",
        "--class",
        "work",
        "--",
        "sh",
        "-c",
        "mkdir locked && touch locked/file && chmod 500 locked",
    ]);
    let (code, view) = fleet.wait(job1);
    assert_eq!(code, 0, "{view}");
    assert_eq!(view["machine"], "a");
    let attempt1 = view["attempt"].as_str().unwrap().to_owned();

    // Wait a couple observation rounds so a clean attempt would have released its reservation.
    std::thread::sleep(Duration::from_millis(800));

    // Capacity shows `a` is quarantined, not ready, and still holding attempt1's reservation.
    let cap = fleet.json(&["capacity"]);
    let cap_a = cap.as_array().unwrap().iter().find(|m| m["machine"] == "a").unwrap();
    assert_eq!(cap_a["ready"], Value::Bool(false), "{cap_a}");
    assert_eq!(cap_a["quarantines"].as_array().unwrap().len(), 1, "{cap_a}");
    assert!(cap_a["problem"].as_str().unwrap().contains("quarantined"), "{cap_a}");
    assert!(
        cap_a["reservations"]
            .as_array()
            .unwrap()
            .contains(&Value::String(attempt1.clone())),
        "quarantined reservation must stay charged: {cap_a}"
    );

    // Job 2 must land on `b`, and `explain` must say `a` was excluded because it is quarantined.
    let job2 = fleet.submit(&["--no-source", "--class", "work", "--", "true"]);
    let (code, view2) = fleet.wait(job2);
    assert_eq!(code, 0, "{view2}");
    assert_eq!(view2["machine"], "b");
    let explained = fleet.json(&["explain", &job2.to_string()]);
    let lines: Vec<&str> = explained["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("a: excluded. The machine is quarantined")),
        "{lines:?}"
    );

    // Restarting the service reproduces the open quarantine on `a` (B5 replay).
    fleet.stop_service();
    fleet.start_service();
    let cap_replayed = fleet.json(&["capacity"]);
    let cap_a_replayed = cap_replayed
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["machine"] == "a")
        .unwrap();
    assert_eq!(
        cap_a_replayed["quarantines"].as_array().unwrap().len(),
        1,
        "{cap_a_replayed}"
    );
    assert!(
        cap_a_replayed["reservations"]
            .as_array()
            .unwrap()
            .contains(&Value::String(attempt1.clone())),
        "{cap_a_replayed}"
    );

    // Unlock the directory so teardown and future runs on `a` are clean.
    let locked = fleet.path("worker-a").join("jobs").join(&attempt1).join("locked");
    if locked.exists() {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(fleet.path("worker-a").join("jobs").join(&attempt1));
    }

    // Client and worker credentials cannot clear the quarantine.
    for token_file in ["token", "worker-a.token"] {
        let refused = fleet.fleet_with_token(token_file, fleet.root.path(), &["clear-quarantine", "a", &attempt1]);
        assert!(!refused.status.success(), "{token_file} should be refused");
    }

    // Operator clears the quarantine, releasing the reservation and making `a` ready again.
    let cleared = fleet.json_with_token("operator.token", &["clear-quarantine", "a", &attempt1]);
    assert_eq!(cleared["quarantines"].as_array().unwrap().len(), 0, "{cleared}");
    assert!(cleared["reservations"].as_array().unwrap().is_empty(), "{cleared}");
    fleet.wait_ready(&["a"]);

    let audit = std::fs::read_to_string(fleet.path("service-data").join("quarantines.jsonl")).unwrap();
    let entry: Value = serde_json::from_str(audit.lines().last().unwrap()).unwrap();
    assert_eq!(entry["operator"], "ops-test");
    assert_eq!(entry["machine"], "a");
    assert_eq!(entry["attempt"], attempt1);

    // Next job goes back to `a` (the faster machine).
    let job3 = fleet.submit(&["--no-source", "--class", "work", "--", "true"]);
    let (code, view3) = fleet.wait(job3);
    assert_eq!(code, 0, "{view3}");
    assert_eq!(view3["machine"], "a");
}

#[path = "quarantine/mod.rs"]
mod quarantine;
#[path = "threads/mod.rs"]
mod threads;
