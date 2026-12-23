use super::super::github::ReleaseAsset;
use super::super::model::{CheckStatus, RunnerRole, SshTransport};
use super::super::remote::{
    FleetRemote, InstallRequest, parse_doctor, parse_posix_probe, parse_windows_probe, posix_doctor, probe_script,
    windows_doctor,
};
use super::*;

fn asset(platform: &str, version: &str, extension: &str) -> ReleaseAsset {
    let name = format!("actions-runner-{platform}-{version}.{extension}");
    ReleaseAsset {
        url: format!("https://github.com/actions/runner/releases/download/v{version}/{name}"),
        name,
        version: version.into(),
        sha256: Some("a".repeat(64)),
    }
}

#[test]
fn tailscale_transport_keeps_payload_on_stdin() {
    let mut host = example_inventory().find_host("linux-canary").unwrap().clone();
    host.ssh_transport = SshTransport::Tailscale;
    let (command, input) = recording_remote().1.script_command(&host, "secret-payload").unwrap();
    assert_eq!(command, ["tailscale", "ssh", "linux-canary", "bash -s"]);
    assert_eq!(input, "secret-payload");
    assert!(!command.join(" ").contains("secret-payload"));
}

#[cfg(unix)]
#[test]
fn tailscale_transport_uses_cli_mode_and_runs_the_remote_script() {
    use std::os::unix::fs::PermissionsExt;

    use super::super::process::SubprocessRunner;

    let directory = tempfile::tempdir().unwrap();
    let program = directory.path().join("tailscale");
    std::fs::write(
        &program,
        r#"#!/bin/sh
if [ "$TAILSCALE_BE_CLI" != 1 ]; then
    printf '%s\n' 'The Tailscale GUI failed to start.'
    exit 0
fi
[ "$1" = ssh ] && [ "$3" = 'bash -s' ] || exit 1
exec /bin/bash -s
"#,
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let remote = RemoteClient::new(
        Arc::new(SubprocessRunner),
        Duration::from_secs(10),
        Programs {
            tailscale: program.to_string_lossy().into_owned(),
            ..Programs::default()
        },
    );
    let mut host = example_inventory().find_host("linux-canary").unwrap().clone();
    host.ssh_transport = SshTransport::Tailscale;
    let output = remote.run_script(&host, "printf 'RF1\\trunner-01\\n'", None).unwrap();
    assert_eq!(output, "RF1\trunner-01\n");
}

#[test]
fn openssh_transport_is_batch_and_strict() {
    let host = example_inventory().find_host("studio").unwrap().clone();
    let (command, _) = recording_remote().1.script_command(&host, "x").unwrap();
    let joined = command.join(" ");
    for option in [
        "BatchMode=yes",
        "ConnectTimeout=15",
        "StrictHostKeyChecking=yes",
        "ForwardAgent=no",
    ] {
        assert!(joined.contains(option), "{joined}");
    }
    assert_eq!(&command[command.len() - 3..], ["--", "studio", "bash -s"]);
}

#[test]
fn posix_probe_parser_ignores_login_banner() {
    let out = "Welcome\nRF1\tmac-01\t/Users/a/gh-runners/r1\ttrue\tactive\t2.336.0\n";
    let runner = &parse_posix_probe(out).unwrap()["mac-01"];
    assert!(runner.configured);
    assert_eq!(runner.service_state, "active");
    assert_eq!(runner.version.as_deref(), Some("2.336.0"));
}

#[test]
fn windows_probe_parser_handles_single_object() {
    let out = r#"{"name":"windows-01","path":"C:\\gh-runners\\runner-01","configured":true,"service":"Running","version":"2.336.0"}"#;
    assert_eq!(parse_windows_probe(out).unwrap()["windows-01"].service_state, "running");
    let list = r#"[{"name":"a","path":"p","configured":false,"service":"missing","version":null}]"#;
    assert_eq!(parse_windows_probe(list).unwrap()["a"].version, None);
}

#[test]
fn windows_probe_values_are_truthy_the_python_way() {
    let rows = r#"[
        {"name":"a","path":"p","configured":[],"service":"missing","version":0},
        {"name":"b","path":"p","configured":{},"service":"missing","version":[]},
        {"name":"c","path":"p","configured":[1],"service":"running","version":2}
    ]"#;
    let runners = parse_windows_probe(rows).unwrap();
    let configured: Vec<(bool, Option<&str>)> =
        runners.values().map(|r| (r.configured, r.version.as_deref())).collect();
    assert_eq!(configured, [(false, None), (false, None), (true, Some("2"))]);
}

#[test]
fn malformed_probe_is_rejected() {
    assert_eq!(
        parse_posix_probe("unrelated output").unwrap_err().0,
        "host returned no recognizable runner probe data"
    );
    assert_eq!(
        parse_posix_probe("RF1\tonly\tthree").unwrap_err().0,
        "malformed runner probe row: 'RF1\\tonly\\tthree'"
    );
    assert_eq!(
        parse_windows_probe("[]").unwrap_err().0,
        "host returned no runner probe data"
    );
}

#[test]
fn doctor_and_probe_scripts_are_read_only() {
    let inventories = [example_inventory(), load(&super::windows_logon::logon_toml()).unwrap()];
    for host in inventories.iter().flat_map(|i| &i.hosts) {
        let scripts = [
            probe_script(host),
            if host.is_windows() {
                windows_doctor(host)
            } else {
                posix_doctor(host)
            },
        ];
        for script in scripts {
            let lowered = script.to_lowercase();
            for mutation in [
                "svc.sh",
                "config.sh",
                "config.cmd",
                "rm ",
                "start-service",
                "stop-service",
                "systemctl start",
                "systemctl stop",
                "launchctl load",
                "launchctl bootstrap",
                "sudo -s",
                "enable-scheduledtask",
                "start-scheduledtask",
                "stop-scheduledtask",
                "register-scheduledtask",
                "/setacvalueindex",
                "/setdcvalueindex",
                "/setactive",
                "set-itemproperty",
                "new-itemproperty",
                "reg add",
            ] {
                assert!(
                    !lowered.contains(mutation),
                    "{} read-only script contains {mutation}",
                    host.id
                );
            }
        }
    }
}

/// `svc.sh` on a Mac writes the plist's full path to `.service`. `launchctl print
/// gui/UID//path` prints the login domain and exits 0 whatever the path names.
#[cfg(unix)]
#[test]
fn launchagent_probe_reports_only_loaded_services_active() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let launchctl = directory.path().join("launchctl");
    std::fs::write(
        &launchctl,
        "#!/bin/sh\ncase \"$2\" in\n  gui/*//*) exit 0 ;;\n  gui/*/actions.runner.demo.loaded) exit 0 ;;\n  *) exit 113 ;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut host = example_inventory().find_host("studio").unwrap().clone();
    host.root = directory.path().to_string_lossy().into_owned();
    host.runners.truncate(1);
    host.runners[0].replaces = None;
    let runner = directory.path().join(&host.runners[0].directory);
    std::fs::create_dir_all(&runner).unwrap();
    std::fs::write(runner.join(".runner"), "{}").unwrap();

    let path = format!("{}:{}", directory.path().display(), std::env::var("PATH").unwrap());
    for (service, expected) in [
        (
            "/Users/demo/Library/LaunchAgents/actions.runner.demo.loaded.plist\n",
            "active",
        ),
        (
            "/Users/demo/Library/LaunchAgents/actions.runner.demo.gone.plist\n",
            "inactive",
        ),
        ("actions.runner.demo.loaded", "active"),
        ("", "uninstalled"),
    ] {
        std::fs::write(runner.join(".service"), service).unwrap();
        let output = std::process::Command::new("/bin/bash")
            .args(["-c", &probe_script(&host)])
            .env("PATH", &path)
            .output()
            .unwrap();
        let rows = parse_posix_probe(&String::from_utf8(output.stdout).unwrap()).unwrap();
        assert_eq!(rows[&host.runners[0].name].service_state, expected, "{service:?}");
    }
}

#[test]
fn windows_doctor_power_checks_parse_as_tagged_rows() {
    let out = "RFD\tpower:ac-display\tpass\tAC display off never happens\nRFD\tpower:connected-standby\twarn\tModern Standby disconnects networking on AC\n";
    let checks = parse_doctor("windows", out).unwrap();
    let names: Vec<&str> = checks.iter().map(|c| c.check.as_str()).collect();
    assert_eq!(names, ["power:ac-display", "power:connected-standby"]);
    assert_eq!(checks[1].status, CheckStatus::Warn);
}

#[test]
fn doctor_parser_is_non_mutating_tagged_data() {
    let checks = parse_doctor("studio", "RFDoops\nRFD\tssh\tpass\tconnected\n").unwrap();
    assert_eq!(checks[0].detail, "connected");
}

#[test]
fn windows_transport_uses_line_framed_stdin_without_exposing_token() {
    let inventory = example_inventory();
    let host = inventory.find_host("windows").unwrap();
    let (commands, remote) = recording_remote();
    remote
        .install(
            host,
            &host.runners[0],
            &InstallRequest {
                asset: &asset("win-arm64", "2.999.0", "zip"),
                token: "short-lived-secret",
                organization_url: &inventory.organization.url,
                runner_group: inventory.organization.runner_group.as_deref().unwrap_or_default(),
                service_password: &secret("transient-password"),
                sudo_password: &Transient::NONE,
            },
        )
        .unwrap();
    let command = commands.last().unwrap().command.join(" ");
    let input = sent(&commands);
    assert!(command.contains("powershell.exe"));
    assert!(command.contains("[Console]::In.ReadLine()"));
    for secret in ["short-lived-secret", "transient-password"] {
        assert!(!command.contains(secret));
        assert!(!input.contains(secret));
    }
    assert!(input.ends_with('\n') && input.trim().lines().count() == 1);
    let decoded = decoded(&commands);
    assert!(decoded.contains("$env:RF_TOKEN = 'short-lived-secret'"));
    assert!(decoded.contains("$env:RF_SERVICE_PASSWORD = 'transient-password'"));
    assert!(decoded.contains("$env:RF_SUDO_PASSWORD = ''"));
    assert!(decoded.contains("$env:RF_LABELS = 'fleet,windows-build,tauri,host-windows,windows-e2e'"));
}

#[test]
fn posix_install_runs_every_service_change_through_run_as_root() {
    let inventory = example_inventory();
    let host = inventory.find_host("linux-canary").unwrap();
    let (commands, remote) = recording_remote();
    let mut asset = asset("linux-x64", "2.330.0", "tar.gz");
    asset.sha256 = None;
    remote
        .install(
            host,
            &host.runners[0],
            &InstallRequest {
                asset: &asset,
                token: "registration-token",
                organization_url: "https://github.com/acme",
                runner_group: "trusted",
                service_password: &Transient::NONE,
                sudo_password: &secret("typed-sudo"),
            },
        )
        .unwrap();
    let input = sent(&commands);
    assert!(input.contains("\nRF_SUDO_PASSWORD=typed-sudo\n"));
    assert!(input.contains("\nRF_SERVICE_PASSWORD=''\n"));
    assert!(!input.contains("export RF_"), "{input}");
    assert!(!input.contains("sudo -n ./svc.sh"), "{input}");
    assert_eq!(input.matches("run_as_root() {").count(), 1);
    let definition = input.find("run_as_root() {").unwrap();
    assert!(definition < input.find("run_as_root ./svc.sh install").unwrap());
}

#[test]
fn legacy_restart_and_logs_target_the_legacy_directory() {
    let inventory = example_inventory();
    let (host, runner) = studio(&inventory);
    let legacy = runner.replaces.as_ref().unwrap();
    let (commands, remote) = recording_remote();
    remote
        .restart(host, runner, RunnerRole::Legacy(legacy), &Transient::NONE)
        .unwrap();
    let script = sent(&commands);
    assert!(script.contains("\nroot=\"$HOME\"/actions-runner\n"), "{script}");
    assert!(script.ends_with("echo \"restarted Legacy-Studio\"\n"), "{script}");
    remote.logs(host, runner, RunnerRole::Legacy(legacy), 20).unwrap();
    assert!(sent(&commands).contains("\nroot=\"$HOME\"/actions-runner\n"));
    remote.logs(host, runner, RunnerRole::Declared, 20).unwrap();
    assert!(sent(&commands).contains("\nroot=\"$HOME\"/gh-runners/acme/runner-01\n"));
}

#[test]
fn runnerless_host_probe_accepts_its_empty_answer() {
    for (id, answer) in [
        ("linux", ""),
        ("linux", "Welcome to the build box\n"),
        ("windows", "[]"),
    ] {
        let mut host = example_inventory().find_host(id).unwrap().clone();
        host.runners.clear();
        let remote = RemoteClient::new(
            RecordingRunner::new(move |_| answer.to_string()),
            Duration::from_secs(20),
            Programs::default(),
        );
        assert!(remote.probe(&host).unwrap().is_empty(), "{id} with no runners");
    }
}

#[test]
fn host_with_runners_still_rejects_an_empty_probe() {
    for (id, answer) in [("linux", ""), ("windows", "[]")] {
        let host = example_inventory().find_host(id).unwrap().clone();
        assert!(!host.runners.is_empty());
        let remote = RemoteClient::new(
            RecordingRunner::new(move |_| answer.to_string()),
            Duration::from_secs(20),
            Programs::default(),
        );
        assert!(
            remote.probe(&host).is_err(),
            "{id} declares runners, so an empty probe is an error"
        );
    }
}

/// Runs only the installer's RF_ROOT guard, taken from the real script, with a fake `uname`.
#[cfg(unix)]
fn install_root_guard(home: &str, root: &str, os: &str) -> i32 {
    use std::os::unix::fs::PermissionsExt;

    let script = include_str!("../../../scripts/worker-install.sh");
    let start = script.find("case \"/$RF_ROOT/\" in").unwrap();
    let guard = script.find("case \"$RF_ROOT\" in").unwrap();
    let end = guard + script[guard..].find("\nesac\n").unwrap() + "\nesac\n".len();
    let bin = tempfile::tempdir().unwrap();
    let uname = bin.path().join("uname");
    std::fs::write(&uname, format!("#!/bin/sh\necho {os}\n")).unwrap();
    std::fs::set_permissions(&uname, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap_or_default());
    std::process::Command::new("/bin/bash")
        .arg("-c")
        .arg(&script[start..end])
        .env("HOME", home)
        .env("RF_ROOT", root)
        .env("PATH", path)
        .output()
        .unwrap()
        .status
        .code()
        .unwrap()
}

#[cfg(unix)]
#[test]
fn installer_accepts_the_macos_lane_layout_and_nothing_wider() {
    let home = "/Users/builder";
    assert_eq!(
        install_root_guard(home, "/Users/builder/actions-runners/ios/actions-runner", "Darwin"),
        0
    );
    assert_eq!(
        install_root_guard(home, "/Users/builder/gh-runners/acme/runner-01", "Darwin"),
        0
    );
    for (root, os) in [
        ("/Users/builder/actions-runners/ios/actions-runner", "Linux"),
        ("/Users/builder/actions-runners/a/b/actions-runner", "Darwin"),
        ("/Users/builder/actions-runners/../actions-runner", "Darwin"),
        ("/Users/builder/actions-runners/ios/other", "Darwin"),
        ("/Users/other/actions-runners/ios/actions-runner", "Darwin"),
        ("/Users/builder/elsewhere/runner", "Darwin"),
        ("/Users/builder/gh-runners/../../../tmp/pwn", "Darwin"),
        ("/Users/builder/gh-runners/./acme", "Linux"),
    ] {
        assert_eq!(install_root_guard(home, root, os), 2, "{root} on {os}");
    }
}

/// Substitutes the host-wide lock directory probe in `script` with an isolated per-test
/// temporary directory so parallel checkouts and live fleet workers never contend on the
/// real `/run/lock` or `/tmp` lock file during tests.
#[cfg(unix)]
fn with_test_lock_dir(script: &str, lock_dir: &std::path::Path) -> String {
    assert!(
        script.contains(super::super::remote::POSIX_LOCK_DIR_PROBE),
        "expected POSIX_LOCK_DIR_PROBE in worker script"
    );
    script.replacen(
        super::super::remote::POSIX_LOCK_DIR_PROBE,
        &format!("_rf_lock_dir='{}'\n", lock_dir.display()),
        1,
    )
}

#[cfg(unix)]
pub(super) fn test_mutation_lock(lock_dir: &std::path::Path) -> String {
    with_test_lock_dir(super::super::remote::POSIX_MUTATION_LOCK_SH, lock_dir)
}

#[cfg(unix)]
#[test]
fn worker_mutation_lock_blocks_retry_while_disconnected_worker_still_runs() {
    use std::io::Write as _;
    use std::process::Stdio;
    use std::time::Instant;

    let worker_home = tempfile::tempdir().unwrap();
    let lock_sh = test_mutation_lock(worker_home.path());
    let started = worker_home.path().join("started");
    let completed = worker_home.path().join("completed");
    let release = worker_home.path().join("release");

    // Simulate worker #1 continuing its mutation on the remote host after the local SSH
    // connection timed out and released local change.lock. It holds the lock until the test
    // has seen the blocked retry, however slow this machine is.
    let worker1_script = format!(
        "{lock_sh}\nprintf started > '{}'\ni=0\nwhile [ ! -e '{}' ] && [ \"$i\" -lt 600 ]; do sleep 0.05; i=$((i + 1)); done\nprintf completed > '{}'\n",
        started.display(),
        release.display(),
        completed.display(),
    );
    let mut worker1 = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", worker_home.path())
        .env_remove("XDG_STATE_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    worker1
        .stdin
        .take()
        .unwrap()
        .write_all(worker1_script.as_bytes())
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while !started.exists() {
        assert!(Instant::now() < deadline, "worker 1 never acquired mutation.lock");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Retry #2 connects while worker #1 is still mutating the machine: must fail with exit 75.
    let retry_script = format!("{lock_sh}\necho RETRY_OK\n");
    let mut retry2 = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", worker_home.path())
        .env_remove("XDG_STATE_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    retry2.stdin.take().unwrap().write_all(retry_script.as_bytes()).unwrap();
    let out2 = retry2.wait_with_output().unwrap();
    let worker1_still_running = !completed.exists();
    std::fs::write(&release, "").unwrap();
    assert!(
        worker1_still_running,
        "worker 1 should still be running when retry 2 was observed"
    );
    assert_eq!(
        out2.status.code(),
        Some(75),
        "{}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out2.stderr).contains("Another runner change is still running"),
        "{}",
        String::from_utf8_lossy(&out2.stderr)
    );

    // Once worker #1 finishes, retry #3 acquires mutation.lock cleanly.
    let out1 = worker1.wait_with_output().unwrap();
    assert!(out1.status.success(), "{}", String::from_utf8_lossy(&out1.stderr));
    assert!(completed.exists());

    let mut retry3 = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", worker_home.path())
        .env_remove("XDG_STATE_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    retry3.stdin.take().unwrap().write_all(retry_script.as_bytes()).unwrap();
    let out3 = retry3.wait_with_output().unwrap();
    assert!(out3.status.success(), "{}", String::from_utf8_lossy(&out3.stderr));
    assert_eq!(String::from_utf8_lossy(&out3.stdout).trim(), "RETRY_OK");
}

#[cfg(unix)]
#[test]
fn worker_mutation_lock_is_not_retained_by_detached_service_helper() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    let inventory = example_inventory();
    let (host, runner) = studio(&inventory);
    let (commands, remote) = recording_remote();
    remote
        .restart(host, runner, RunnerRole::Declared, &Transient::NONE)
        .unwrap();

    let worker_home = tempfile::tempdir().unwrap();
    let restart_script = with_test_lock_dir(&sent(&commands), worker_home.path());
    let lock_sh = test_mutation_lock(worker_home.path());
    let runner_dir = worker_home.path().join("gh-runners/acme/runner-01");
    std::fs::create_dir_all(&runner_dir).unwrap();
    let helper_pid_file = worker_home.path().join("helper.pid");
    let svc_sh = runner_dir.join("svc.sh");
    std::fs::write(
        &svc_sh,
        r#"#!/bin/sh
if [ "$1" = start ]; then
  sleep 10 </dev/null >/dev/null 2>&1 &
  printf '%s' "$!" > "$HELPER_PID_FILE"
fi
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&svc_sh, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Run the real generated POSIX service_script whose svc.sh leaves a detached helper behind.
    let mut worker1 = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", worker_home.path())
        .env_remove("XDG_STATE_HOME")
        .env("HELPER_PID_FILE", &helper_pid_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    worker1
        .stdin
        .take()
        .unwrap()
        .write_all(restart_script.as_bytes())
        .unwrap();
    let out1 = worker1.wait_with_output().unwrap();
    assert!(out1.status.success(), "{}", String::from_utf8_lossy(&out1.stderr));
    assert!(
        String::from_utf8_lossy(&out1.stdout).contains("restarted"),
        "{}",
        String::from_utf8_lossy(&out1.stdout)
    );

    let helper_pid = std::fs::read_to_string(&helper_pid_file).unwrap().trim().to_string();
    let helper_still_alive = std::process::Command::new("/bin/kill")
        .args(["-0", &helper_pid])
        .status()
        .unwrap()
        .success();

    // Even while the detached service helper is still alive, the next mutation must acquire
    // mutation.lock immediately instead of failing with exit 75.
    let retry_script = format!("{lock_sh}\necho RETRY_OK\n");
    let mut retry = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", worker_home.path())
        .env_remove("XDG_STATE_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    retry.stdin.take().unwrap().write_all(retry_script.as_bytes()).unwrap();
    let out2 = retry.wait_with_output().unwrap();

    let _ = std::process::Command::new("/bin/kill")
        .args(["-KILL", &helper_pid])
        .status();

    assert!(
        helper_still_alive,
        "expected detached service helper to still be running"
    );
    assert!(
        out2.status.success(),
        "detached service helper must not hold mutation.lock after worker exits: exit={:?} stderr={}",
        out2.status.code(),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out2.stdout).trim(), "RETRY_OK");
}

#[cfg(unix)]
#[test]
fn locked_runner_timeout_disconnects_transport_while_worker_mutation_lock_blocks_retry() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    use super::super::process::{CommandRunner, LockedSubprocessRunner, NonZeroExit};

    let dir = tempfile::tempdir().unwrap();
    let lock_sh = test_mutation_lock(dir.path());
    let worker_home = dir.path().join("worker-home");
    std::fs::create_dir_all(&worker_home).unwrap();
    let started = dir.path().join("worker.started");
    let release = dir.path().join("worker.release");
    let completed = dir.path().join("worker.completed");

    // Fake SSH transport that spawns the worker `bash -s` in a separate session (setsid),
    // mimicking a remote host whose worker survives after local `ssh` is SIGKILL'd on timeout.
    let fake_ssh = dir.path().join("fake-ssh");
    std::fs::write(
        &fake_ssh,
        format!(
            r#"#!/usr/bin/env perl
use strict;
use warnings;
no warnings 'exec';
use POSIX qw(setsid);
local $/;
my $script = <STDIN>;
pipe(my $r, my $w) or die "pipe: $!\n";
my $pid = fork();
die "fork: $!\n" unless defined $pid;
if ($pid == 0) {{
    close($w);
    setsid() > 0 or die "setsid: $!\n";
    open(STDIN, "<&", $r) or die "dup stdin: $!\n";
    close($r);
    $ENV{{HOME}} = q({});
    delete $ENV{{XDG_STATE_HOME}};
    exec("/bin/bash", "-s") or die "exec bash: $!\n";
}}
close($r);
print $w $script;
close($w);
waitpid($pid, 0);
my $st = $?;
exit($st & 127 ? 128 + ($st & 127) : $st >> 8);
"#,
            worker_home.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let change_lock_path = dir.path().join("change.lock");
    let acquire_change_lock = || {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&change_lock_path)
                .unwrap();
            match f.try_lock() {
                Ok(()) => return Arc::new(f),
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Err(e) => panic!("failed to acquire change.lock after timeout: {e}"),
            }
        }
    };

    // 1. First change times out locally while the detached worker keeps mutating until released.
    let worker1_script = format!(
        "{lock_sh}\nprintf started > '{}'\ni=0\nwhile [ ! -f '{}' ] && [ \"$i\" -lt 200 ]; do\n  i=$((i + 1))\n  sleep 0.05\ndone\nprintf completed > '{}'\n",
        started.display(),
        release.display(),
        completed.display(),
    );
    let lock1 = acquire_change_lock();
    let runner1 = LockedSubprocessRunner::new(Arc::clone(&lock1));
    let cmd = [fake_ssh.to_string_lossy().into_owned()];
    let err1 = runner1
        .run(
            &cmd,
            Some(&worker1_script),
            Duration::from_millis(750),
            NonZeroExit::Return,
        )
        .expect_err("first transport must time out while worker still runs");
    assert!(err1.output.contains("timed out"), "{err1}");
    drop(runner1);
    drop(lock1);

    let deadline = Instant::now() + Duration::from_secs(5);
    while !started.exists() {
        assert!(Instant::now() < deadline, "detached worker never started");
        std::thread::sleep(Duration::from_millis(20));
    }

    // 2. Local change.lock is now free, so retry #2 starts a new LockedSubprocessRunner —
    //    but the surviving worker's mutation.lock blocks it with exit 75.
    let retry_script = format!("{lock_sh}\necho RETRY_OK\n");
    let lock2 = acquire_change_lock();
    let runner2 = LockedSubprocessRunner::new(Arc::clone(&lock2));
    let out2 = runner2
        .run(&cmd, Some(&retry_script), Duration::from_secs(5), NonZeroExit::Return)
        .unwrap();
    assert_eq!(out2.returncode, 75, "stderr={}", out2.stderr);
    assert!(
        out2.stderr.contains("Another runner change is still running"),
        "{}",
        out2.stderr
    );
    assert!(
        !completed.exists(),
        "surviving worker should still be active when retry #2 was rejected"
    );
    drop(runner2);
    drop(lock2);

    // 3. Release the surviving worker; once it finishes, retry #3 acquires both locks and succeeds.
    std::fs::write(&release, "go").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !completed.exists() {
        assert!(Instant::now() < deadline, "surviving worker never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Give the kernel a moment to close fd 9 after the marker write.
    let mut succeeded = false;
    let retry_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < retry_deadline {
        let lock3 = acquire_change_lock();
        let runner3 = LockedSubprocessRunner::new(Arc::clone(&lock3));
        let out3 = runner3
            .run(&cmd, Some(&retry_script), Duration::from_secs(5), NonZeroExit::Return)
            .unwrap();
        drop(runner3);
        drop(lock3);
        if out3.returncode == 0 {
            assert_eq!(out3.stdout.trim(), "RETRY_OK");
            succeeded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        succeeded,
        "retry #3 should succeed once surviving worker releases mutation.lock"
    );
}

#[cfg(unix)]
#[test]
fn worker_mutation_lock_survives_sighup_and_stops_service_child_on_sigterm() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use std::time::Instant;

    let inventory = example_inventory();
    let (host, runner) = studio(&inventory);
    let (commands, remote) = recording_remote();
    remote
        .restart(host, runner, RunnerRole::Declared, &Transient::NONE)
        .unwrap();

    let worker_home = tempfile::tempdir().unwrap();
    let restart_script = with_test_lock_dir(&sent(&commands), worker_home.path());
    let lock_sh = test_mutation_lock(worker_home.path());
    let runner_dir = worker_home.path().join("gh-runners/acme/runner-01");
    std::fs::create_dir_all(&runner_dir).unwrap();
    let started = worker_home.path().join("svc.started");
    let release = worker_home.path().join("svc.release");
    let svc_pid_file = worker_home.path().join("svc.pid");
    let svc_sh = runner_dir.join("svc.sh");
    std::fs::write(
        &svc_sh,
        r#"#!/bin/sh
if [ "$1" = start ]; then
  printf '%s' "$$" > "$SVC_PID_FILE"
  printf 'started' > "$SVC_STARTED"
  i=0
  while [ ! -f "$SVC_RELEASE" ] && [ "$i" -lt 200 ]; do
    i=$((i + 1))
    sleep 0.05
  done
fi
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&svc_sh, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 1. SIGHUP to the worker shell (e.g. sshd hangup on disconnect) must NOT release
    //    mutation.lock while the foreground ./svc.sh command is still running.
    let mut worker1 = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", worker_home.path())
        .env_remove("XDG_STATE_HOME")
        .env("SVC_STARTED", &started)
        .env("SVC_RELEASE", &release)
        .env("SVC_PID_FILE", &svc_pid_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    worker1
        .stdin
        .take()
        .unwrap()
        .write_all(restart_script.as_bytes())
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while !started.exists() {
        assert!(Instant::now() < deadline, "svc.sh never started");
        std::thread::sleep(Duration::from_millis(15));
    }

    let hup = std::process::Command::new("/bin/kill")
        .args(["-HUP", &worker1.id().to_string()])
        .status()
        .unwrap();
    assert!(hup.success());
    std::thread::sleep(Duration::from_millis(100));

    let retry_script = format!("{lock_sh}\necho RETRY_OK\n");
    let run_retry = || {
        let mut cmd = std::process::Command::new("/bin/bash")
            .arg("-s")
            .env("HOME", worker_home.path())
            .env_remove("XDG_STATE_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        cmd.stdin.take().unwrap().write_all(retry_script.as_bytes()).unwrap();
        cmd.wait_with_output().unwrap()
    };

    let blocked = run_retry();
    assert_eq!(
        blocked.status.code(),
        Some(75),
        "SIGHUP must not release mutation.lock while svc.sh is still running: stderr={}",
        String::from_utf8_lossy(&blocked.stderr)
    );

    std::fs::write(&release, "go").unwrap();
    let out1 = worker1.wait_with_output().unwrap();
    assert!(out1.status.success(), "{}", String::from_utf8_lossy(&out1.stderr));
    let after_hup = run_retry();
    assert!(after_hup.status.success());

    // 2. SIGTERM to the worker shell must stop the foreground ./svc.sh child BEFORE releasing
    //    mutation.lock.
    std::fs::remove_file(&started).unwrap();
    std::fs::remove_file(&release).unwrap();
    std::fs::remove_file(&svc_pid_file).unwrap();

    let mut worker2 = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", worker_home.path())
        .env_remove("XDG_STATE_HOME")
        .env("SVC_STARTED", &started)
        .env("SVC_RELEASE", &release)
        .env("SVC_PID_FILE", &svc_pid_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    worker2
        .stdin
        .take()
        .unwrap()
        .write_all(restart_script.as_bytes())
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while !started.exists() {
        assert!(Instant::now() < deadline, "second svc.sh never started");
        std::thread::sleep(Duration::from_millis(15));
    }

    let term = std::process::Command::new("/bin/kill")
        .args(["-TERM", &worker2.id().to_string()])
        .status()
        .unwrap();
    assert!(term.success());
    let out2 = worker2.wait_with_output().unwrap();
    assert!(!out2.status.success());

    let svc_pid = std::fs::read_to_string(&svc_pid_file).unwrap().trim().to_string();
    let svc_alive = std::process::Command::new("/bin/kill")
        .args(["-0", &svc_pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success();
    if svc_alive {
        let _ = std::process::Command::new("/bin/kill")
            .args(["-KILL", &svc_pid])
            .status();
    }
    assert!(
        !svc_alive,
        "foreground svc.sh must be stopped before worker releases mutation.lock on SIGTERM"
    );

    let after_term = run_retry();
    assert!(
        after_term.status.success(),
        "mutation.lock must be free after worker SIGTERM cleanup: stderr={}",
        String::from_utf8_lossy(&after_term.stderr)
    );
}

#[cfg(unix)]
#[test]
fn worker_mutation_lock_closes_launch_boundary_elevated_sudo_and_shared_lock_races() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use std::time::Instant;

    let run_as_root_sh = include_str!("../../../scripts/run-as-root.sh");
    let dir = tempfile::tempdir().unwrap();
    let lock_dir = dir.path().join("lock-dir");
    std::fs::create_dir_all(&lock_dir).unwrap();
    let lock_sh = test_mutation_lock(&lock_dir);
    let home_a = dir.path().join("home-a");
    let home_b = dir.path().join("home-b");
    let shared_parent = dir.path().join("shared-runners");
    let shared_runner = shared_parent.join("runner-01");
    std::fs::create_dir_all(&home_a).unwrap();
    std::fs::create_dir_all(&home_b).unwrap();
    std::fs::create_dir_all(&shared_runner).unwrap();

    // 1. TERM arriving at BOTH boundaries:
    //    (a) the first command executed while `_rf_defer_sig` is already 1 (which under the old
    //        ordering was `_rf_pending_sig=""`, erasing cancellation before launch), and
    //    (b) `_rf_active_pid=$!` right after launching the helper,
    //    must preserve cancellation and prevent the helper from completing after mutation.lock drops.
    for (name, trigger) in [
        ("after-defer-on", "[ \"$_rf_defer_sig\" -eq 1 ]"),
        ("at-pid-capture", "[ \"$BASH_COMMAND\" = \"_rf_active_pid=\\$!\" ]"),
    ] {
        let race_done = dir.path().join(format!("race-{name}.done"));
        let race_script = format!(
            "set -euo pipefail\nset -T\n{lock_sh}\n_rf_fired=0\ntrap 'if [ \"$_rf_fired\" -eq 0 ] && {trigger}; then _rf_fired=1; kill -TERM $$; fi' DEBUG\n_rf_run /bin/sh -c 'sleep 0.5; printf leaked > \"$RACE_DONE\"'\n"
        );
        let mut race_proc = std::process::Command::new("/bin/bash")
            .arg("-s")
            .env("HOME", &home_a)
            .env("RACE_DONE", &race_done)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        race_proc
            .stdin
            .take()
            .unwrap()
            .write_all(race_script.as_bytes())
            .unwrap();
        let race_out = race_proc.wait_with_output().unwrap();
        assert!(!race_out.status.success(), "TERM at {name} must terminate worker");
        std::thread::sleep(Duration::from_millis(600));
        assert!(
            !race_done.exists(),
            "helper at {name} must not finish after worker releases mutation.lock"
        );
    }

    // 2. Elevated `run_as_root` (`sudo`) taking longer than 200ms (and even ignoring TERM,
    //    simulating EPERM on `kill -0` / `kill -TERM` when sudo directly execs as root)
    //    must keep `mutation.lock` held until the elevated command exits.
    //    This fake `sudo` also explicitly DENIES `/bin/sh` / `sh` to mirror narrowly scoped sudo.
    let fake_bin = dir.path().join("bin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let sudo_started = dir.path().join("sudo.started");
    let sudo_finished = dir.path().join("sudo.finished");
    let sudo_release = dir.path().join("sudo.release");
    let fake_tmpfiles = fake_bin.join("systemd-tmpfiles");
    std::fs::write(&fake_tmpfiles, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&fake_tmpfiles, std::fs::Permissions::from_mode(0o755)).unwrap();

    let fake_sudo = fake_bin.join("sudo");
    std::fs::write(
        &fake_sudo,
        r#"#!/bin/sh
if [ "$1" = "-n" ] && [ "$2" = "true" ]; then
  exit 0
fi
if [ "$1" = "-n" ]; then
  shift
fi
case "$1" in
  /bin/sh|sh|touch|chmod)
    echo "sudo: privileged '$1' denied" >&2
    exit 1
    ;;
  systemd-tmpfiles)
    if [ "$2" != "--create" ] || [ ! -f "$3" ]; then
      echo "systemd-tmpfiles: invalid args $*" >&2
      exit 1
    fi
    chmod 0755 "$RO_LOCK_DIR"
    perl -e '
      my ($conf) = @ARGV;
      open my $fh, "<", $conf or die "open $conf: $!\n";
      my $line = <$fh>;
      close $fh;
      $line =~ /^f\s+(.+?)\s+([0-7]{3,4})\s+\S+\s+\S+\s+\S+\s*$/ or die "bad rule: $line\n";
      my ($target, $mode) = ($1, oct($2));
      die "symlink refused: $target\n" if -l $target;
      umask 0077;
      if (! -e $target) {
        open my $out, ">>", $target or die "open $target: $!\n";
        close $out;
      }
      chmod($mode, $target) or die "chmod $target: $!\n";
    ' "$3"
    rc=$?
    chmod 0555 "$RO_LOCK_DIR"
    exit "$rc"
    ;;
  ./svc.sh)
    exit 0
    ;;
esac
trap '' TERM
printf started > "$SUDO_STARTED"
# Hold the lock until the test has seen the blocked retry, however slow this machine is.
i=0
while [ ! -e "$SUDO_RELEASE" ] && [ "$i" -lt 600 ]; do
  sleep 0.05
  i=$((i + 1))
done
printf done > "$SUDO_FINISHED"
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_sudo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap_or_default());

    let sudo_script = format!("set -euo pipefail\n{run_as_root_sh}\n{lock_sh}\nrun_as_root fake-op\n");
    let mut sudo_worker = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_a)
        .env("PATH", &path_env)
        .env("SUDO_STARTED", &sudo_started)
        .env("SUDO_FINISHED", &sudo_finished)
        .env("SUDO_RELEASE", &sudo_release)
        .env("RO_LOCK_DIR", &lock_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    sudo_worker
        .stdin
        .take()
        .unwrap()
        .write_all(sudo_script.as_bytes())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sudo_started.exists() {
        assert!(Instant::now() < deadline, "fake sudo never started");
        std::thread::sleep(Duration::from_millis(15));
    }
    let _ = std::process::Command::new("/bin/kill")
        .args(["-TERM", &sudo_worker.id().to_string()])
        .status();
    // Wait 300ms (past the 200ms non-elevated grace period) while elevated sudo ignores TERM.
    std::thread::sleep(Duration::from_millis(300));
    let retry_script = format!("{lock_sh}\necho RETRY_OK\n");
    let mut retry_during_sudo = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_a)
        .env("XDG_STATE_HOME", dir.path().join("different-xdg"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    retry_during_sudo
        .stdin
        .take()
        .unwrap()
        .write_all(retry_script.as_bytes())
        .unwrap();
    let retry_during_out = retry_during_sudo.wait_with_output().unwrap();
    let sudo_still_running = !sudo_finished.exists();
    std::fs::write(&sudo_release, "").unwrap();
    assert!(sudo_still_running, "fake sudo finished before the retry was observed");
    assert_eq!(
        retry_during_out.status.code(),
        Some(75),
        "retry must stay blocked while elevated sudo runs (and across different XDG_STATE_HOME): stderr={}",
        String::from_utf8_lossy(&retry_during_out.stderr)
    );
    let sudo_out = sudo_worker.wait_with_output().unwrap();
    assert!(!sudo_out.status.success());
    assert!(
        sudo_finished.exists(),
        "elevated sudo must finish cleanly rather than being abandoned or SIGKILLed early"
    );

    // 2b. When an elevated `sudo` child itself dies from SIGTERM (exit 143) while the worker
    //     also received SIGTERM, `_rf_run_elevated` must return promptly and release mutation.lock
    //     (never spin on cached `wait` exit status 143).
    let sudo_killed_started = dir.path().join("sudo-killed.started");
    let fake_sudo_killed = dir.path().join("bin-killed");
    std::fs::create_dir_all(&fake_sudo_killed).unwrap();
    let fake_sudo_k = fake_sudo_killed.join("sudo");
    std::fs::write(
        &fake_sudo_k,
        r#"#!/bin/sh
if [ "$1" = "-n" ] && [ "$2" = "true" ]; then
  exit 0
fi
printf started > "$SUDO_KILLED_STARTED"
sleep 0.2
kill -TERM "$$"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_sudo_k, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path_killed = format!(
        "{}:{}",
        fake_sudo_killed.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut sudo_killed_worker = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_a)
        .env("PATH", &path_killed)
        .env("SUDO_KILLED_STARTED", &sudo_killed_started)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    sudo_killed_worker
        .stdin
        .take()
        .unwrap()
        .write_all(sudo_script.as_bytes())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sudo_killed_started.exists() {
        assert!(Instant::now() < deadline, "killed-mode fake sudo never started");
        std::thread::sleep(Duration::from_millis(15));
    }
    let _ = std::process::Command::new("/bin/kill")
        .args(["-TERM", &sudo_killed_worker.id().to_string()])
        .status();
    let exit_deadline = Instant::now() + Duration::from_secs(3);
    let killed_status = loop {
        if let Some(status) = sudo_killed_worker.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= exit_deadline {
            let _ = sudo_killed_worker.kill();
            let _ = sudo_killed_worker.wait();
            panic!("worker spun instead of exiting promptly after elevated sudo died with exit 143");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(!killed_status.success());
    let mut retry_after_killed = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_a)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    retry_after_killed
        .stdin
        .take()
        .unwrap()
        .write_all(retry_script.as_bytes())
        .unwrap();
    let after_killed_out = retry_after_killed.wait_with_output().unwrap();
    assert!(
        after_killed_out.status.success(),
        "mutation.lock must be free after elevated sudo dies with exit 143: stderr={}",
        String::from_utf8_lossy(&after_killed_out.stderr)
    );

    // 3. Read-only host lock dir (`0555`, like root-owned Linux `/run/lock`):
    //    (a) First use with `/bin/sh`, `touch`, and `chmod` all denied in sudo provisions
    //        `runner-fleet-mutation.lock` via administrator-controlled `systemd-tmpfiles --create`
    //        (applying mode `0644` even under `umask 0077`), and different POSIX logins /
    //        `XDG_STATE_HOME` / runner paths all share that one lock inode read-only.
    //    (b) With the lock pre-provisioned by boot-time tmpfiles (`0644`), the narrowly scoped
    //        sudo policy documented in docs/FLEET.md (`true` probe + `./svc.sh`, denying `/bin/sh`,
    //        `touch`, `chmod`, and `systemd-tmpfiles`) succeeds on first use and runs the service.
    let ro_lock_dir = dir.path().join("ro run lock");
    std::fs::create_dir_all(&ro_lock_dir).unwrap();
    let ro_lock_file = ro_lock_dir.join("runner-fleet-mutation.lock");
    // Mirror NixOS's symlinked `/etc/tmpfiles.d/runner-fleet.conf -> /nix/store/...` and
    // include spaces in both the config path and target directory to verify quoting.
    let nix_store_dir = dir.path().join("nix store");
    let etc_tmpfiles_dir = dir.path().join("etc tmpfiles");
    std::fs::create_dir_all(&nix_store_dir).unwrap();
    std::fs::create_dir_all(&etc_tmpfiles_dir).unwrap();
    let tmpfiles_target = nix_store_dir.join("runner-fleet.conf");
    std::fs::write(
        &tmpfiles_target,
        format!("f {} 0644 root root -\n", ro_lock_file.display()),
    )
    .unwrap();
    let tmpfiles_conf = etc_tmpfiles_dir.join("runner-fleet.conf");
    std::os::unix::fs::symlink(&tmpfiles_target, &tmpfiles_conf).unwrap();
    std::fs::set_permissions(&ro_lock_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let ro_lock_sh_no_conf = test_mutation_lock(&ro_lock_dir);
    let ro_lock_sh = ro_lock_sh_no_conf.replace(
        "/etc/tmpfiles.d/runner-fleet.conf",
        &tmpfiles_conf.display().to_string(),
    );

    // Without `/etc/tmpfiles.d/runner-fleet.conf`, a missing lock in a non-writable dir fails
    // closed with tmpfiles provisioning guidance instead of running `sudo touch` or `sudo chmod`.
    let missing_conf_path = dir.path().join("missing-runner-fleet.conf");
    let ro_lock_sh_missing_conf = ro_lock_sh_no_conf.replace(
        "/etc/tmpfiles.d/runner-fleet.conf",
        &missing_conf_path.display().to_string(),
    );
    let missing_conf_script = format!("set -euo pipefail\n{run_as_root_sh}\n{ro_lock_sh_missing_conf}\necho OK\n");
    let mut missing_conf_proc = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_a)
        .env("PATH", &path_env)
        .env("RO_LOCK_DIR", &ro_lock_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    missing_conf_proc
        .stdin
        .take()
        .unwrap()
        .write_all(missing_conf_script.as_bytes())
        .unwrap();
    let missing_conf_out = missing_conf_proc.wait_with_output().unwrap();
    assert_eq!(
        missing_conf_out.status.code(),
        Some(1),
        "missing tmpfiles conf in 0555 dir must fail closed (exit 1)"
    );
    assert!(
        String::from_utf8_lossy(&missing_conf_out.stderr).contains("systemd-tmpfiles --create"),
        "error must include tmpfiles provisioning command: {}",
        String::from_utf8_lossy(&missing_conf_out.stderr)
    );
    assert!(!ro_lock_file.exists(), "must not create lock without tmpfiles conf");

    let shared_started = dir.path().join("shared.started");
    let shared_release = dir.path().join("shared.release");
    let shared_w1 = format!(
        "set -euo pipefail\nRF_ROOT='{}'\n{run_as_root_sh}\n{ro_lock_sh}\nprintf started > '{}'\ni=0\nwhile [ ! -f '{}' ] && [ \"$i\" -lt 200 ]; do i=$((i + 1)); sleep 0.05; done\n",
        shared_runner.display(),
        shared_started.display(),
        shared_release.display(),
    );
    let mut w1 = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_a)
        .env("PATH", &path_env)
        .env("RO_LOCK_DIR", &ro_lock_dir)
        .env("XDG_STATE_HOME", dir.path().join("xdg-a"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    w1.stdin.take().unwrap().write_all(shared_w1.as_bytes()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !shared_started.exists() {
        assert!(Instant::now() < deadline, "shared worker 1 never started");
        std::thread::sleep(Duration::from_millis(15));
    }

    for target in [
        shared_runner.display().to_string(),
        home_b.join("gh-runners/acme/runner-02").display().to_string(),
    ] {
        let shared_w2 = format!("set -euo pipefail\nRF_ROOT='{target}'\n{ro_lock_sh}\necho SHARED_OK\n");
        let mut w2 = std::process::Command::new("/bin/bash")
            .arg("-s")
            .env("HOME", &home_b)
            .env("XDG_STATE_HOME", dir.path().join("xdg-b"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        w2.stdin.take().unwrap().write_all(shared_w2.as_bytes()).unwrap();
        let w2_out = w2.wait_with_output().unwrap();
        assert_eq!(
            w2_out.status.code(),
            Some(75),
            "second POSIX session targeting {target} must share the host lock (exit 75): stderr={}",
            String::from_utf8_lossy(&w2_out.stderr)
        );
    }
    std::fs::write(&shared_release, "go").unwrap();
    let w1_out = w1.wait_with_output().unwrap();
    assert!(w1_out.status.success(), "{}", String::from_utf8_lossy(&w1_out.stderr));
    let lock_mode = std::fs::metadata(ro_lock_dir.join("runner-fleet-mutation.lock"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        lock_mode, 0o644,
        "fallback touch+chmod under umask 0077 must leave host lock world-readable (0644)"
    );

    // Step 3b: Narrowly scoped sudo policy documented in docs/FLEET.md (`sudo -n true` probe +
    // `./svc.sh`, with `/bin/sh`, `touch`, `chmod`, and `systemd-tmpfiles` all denied) succeeds
    // and executes the service command when the host lock is pre-provisioned in a `0555` dir.
    let strict_bin = dir.path().join("bin-strict-sudo");
    std::fs::create_dir_all(&strict_bin).unwrap();
    let strict_svc_ran = dir.path().join("strict-svc.ran");
    let strict_sudo = strict_bin.join("sudo");
    std::fs::write(
        &strict_sudo,
        r#"#!/bin/sh
if [ "$1" = "-n" ] && [ "$2" = "true" ]; then
  exit 0
fi
if [ "$1" = "-n" ]; then
  shift
fi
if [ "$1" = "./svc.sh" ]; then
  printf '%s' "$*" > "$STRICT_SVC_RAN"
  exit 0
fi
echo "sudo: command '$1' not allowed by policy" >&2
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(&strict_sudo, std::fs::Permissions::from_mode(0o755)).unwrap();
    let strict_path = format!("{}:{}", strict_bin.display(), std::env::var("PATH").unwrap_or_default());
    let strict_script = format!("set -euo pipefail\n{run_as_root_sh}\n{ro_lock_sh}\nrun_as_root ./svc.sh start\n");
    let mut strict_proc = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_b)
        .env("PATH", &strict_path)
        .env("STRICT_SVC_RAN", &strict_svc_ran)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    strict_proc
        .stdin
        .take()
        .unwrap()
        .write_all(strict_script.as_bytes())
        .unwrap();
    let strict_out = strict_proc.wait_with_output().unwrap();
    std::fs::set_permissions(&ro_lock_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        strict_out.status.success(),
        "narrowly scoped sudo policy (`true` probe + `./svc.sh`) must succeed with tmpfiles-provisioned host lock: stderr={}",
        String::from_utf8_lossy(&strict_out.stderr)
    );
    assert_eq!(std::fs::read_to_string(&strict_svc_ran).unwrap(), "./svc.sh start");

    // Step 3c: Unreadable lock repair only runs via `systemd-tmpfiles` on a non-symlink in a
    // non-writable directory:
    // - A pre-created mode `000` regular file or symlink in a writable directory stays mode `000`
    //   and the worker exits 1 even when `systemd-tmpfiles` is available (never adopts a planted
    //   path or follows a symlink as root).
    // - A pre-created mode `000` regular file in a `0555` directory is repaired in-place via
    //   `systemd-tmpfiles --create` to `0644` on the same inode and succeeds.
    use std::os::unix::fs::MetadataExt;
    let writable_lock_dir = dir.path().join("writable-lock-dir");
    std::fs::create_dir_all(&writable_lock_dir).unwrap();
    let planted_lock = writable_lock_dir.join("runner-fleet-mutation.lock");
    let writable_tmpfiles_conf = dir.path().join("writable-runner-fleet.conf");
    std::fs::write(
        &writable_tmpfiles_conf,
        format!("f {} 0644 root root -\n", planted_lock.display()),
    )
    .unwrap();
    std::fs::write(&planted_lock, "").unwrap();
    std::fs::set_permissions(&planted_lock, std::fs::Permissions::from_mode(0o000)).unwrap();
    let writable_lock_sh = test_mutation_lock(&writable_lock_dir).replace(
        "/etc/tmpfiles.d/runner-fleet.conf",
        &writable_tmpfiles_conf.display().to_string(),
    );
    let repair_script = format!("set -euo pipefail\n{run_as_root_sh}\n{writable_lock_sh}\necho REPAIRED\n");
    let mut planted_proc = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_a)
        .env("PATH", &path_env)
        .env("RO_LOCK_DIR", &writable_lock_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    planted_proc
        .stdin
        .take()
        .unwrap()
        .write_all(repair_script.as_bytes())
        .unwrap();
    let planted_out = planted_proc.wait_with_output().unwrap();
    let planted_mode = std::fs::metadata(&planted_lock).unwrap().permissions().mode() & 0o777;
    std::fs::set_permissions(&planted_lock, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        planted_out.status.code(),
        Some(1),
        "mode 000 file in writable dir must fail closed (exit 1): stdout={} stderr={}",
        String::from_utf8_lossy(&planted_out.stdout),
        String::from_utf8_lossy(&planted_out.stderr)
    );
    assert_eq!(
        planted_mode, 0o000,
        "writable-dir mode 000 file must not be chmodded by root"
    );

    std::fs::remove_file(&planted_lock).unwrap();
    let outside_target = dir.path().join("outside-secret");
    std::fs::write(&outside_target, "secret").unwrap();
    std::fs::set_permissions(&outside_target, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::os::unix::fs::symlink(&outside_target, &planted_lock).unwrap();
    let mut symlink_proc = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_a)
        .env("PATH", &path_env)
        .env("RO_LOCK_DIR", &writable_lock_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    symlink_proc
        .stdin
        .take()
        .unwrap()
        .write_all(repair_script.as_bytes())
        .unwrap();
    let symlink_out = symlink_proc.wait_with_output().unwrap();
    let outside_mode = std::fs::metadata(&outside_target).unwrap().permissions().mode() & 0o777;
    std::fs::set_permissions(&outside_target, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        symlink_out.status.code(),
        Some(1),
        "symlink in writable dir must fail closed (exit 1): stderr={}",
        String::from_utf8_lossy(&symlink_out.stderr)
    );
    assert_eq!(
        outside_mode, 0o000,
        "symlink target outside lock dir must stay mode 000"
    );

    let ro_lock_file = ro_lock_dir.join("runner-fleet-mutation.lock");
    std::fs::set_permissions(&ro_lock_file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let ino_before = std::fs::metadata(&ro_lock_file).unwrap().ino();
    std::fs::set_permissions(&ro_lock_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let ro_repair_script = format!("set -euo pipefail\n{run_as_root_sh}\n{ro_lock_sh}\necho RO_REPAIRED\n");
    let mut ro_repair_proc = std::process::Command::new("/bin/bash")
        .arg("-s")
        .env("HOME", &home_a)
        .env("PATH", &path_env)
        .env("RO_LOCK_DIR", &ro_lock_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    ro_repair_proc
        .stdin
        .take()
        .unwrap()
        .write_all(ro_repair_script.as_bytes())
        .unwrap();
    let ro_repair_out = ro_repair_proc.wait_with_output().unwrap();
    std::fs::set_permissions(&ro_lock_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ro_meta_after = std::fs::metadata(&ro_lock_file).unwrap();
    assert!(
        ro_repair_out.status.success(),
        "mode 000 regular file in 0555 dir must be repaired in-place via systemd-tmpfiles: stderr={}",
        String::from_utf8_lossy(&ro_repair_out.stderr)
    );
    assert_eq!(ro_meta_after.ino(), ino_before, "repair must preserve the lock inode");
    assert_eq!(
        ro_meta_after.permissions().mode() & 0o777,
        0o644,
        "repair in 0555 dir must set mode 0644"
    );

    // Production POSIX preamble prefers `/run/lock` and `/run`, uses administrator-controlled
    // `systemd-tmpfiles` with a quoted config path (supporting NixOS symlinked `/etc/tmpfiles.d`
    // entries), and never invokes a privileged shell, `touch`, or `chmod`.
    assert!(super::super::remote::POSIX_MUTATION_LOCK_SH.contains("/run/lock"));
    assert!(super::super::remote::POSIX_MUTATION_LOCK_SH.contains("/run"));
    assert!(
        super::super::remote::POSIX_MUTATION_LOCK_SH
            .contains("run_as_root systemd-tmpfiles --create \"/etc/tmpfiles.d/runner-fleet.conf\"")
    );
    assert!(!super::super::remote::POSIX_MUTATION_LOCK_SH.contains("run_as_root /bin/sh"));
    assert!(!super::super::remote::POSIX_MUTATION_LOCK_SH.contains("run_as_root touch"));
    assert!(!super::super::remote::POSIX_MUTATION_LOCK_SH.contains("run_as_root chmod"));

    // Shipped NixOS prerequisites install the dedicated `/etc/tmpfiles.d/runner-fleet.conf` rule
    // via `systemd.tmpfiles.settings."runner-fleet"` (not `00-nixos.conf`), so runtime recovery works.
    let nixos_prereqs = include_str!("../../../scripts/nixos-runner-prerequisites.nix");
    assert!(
        nixos_prereqs.contains(r#"systemd.tmpfiles.settings."runner-fleet"."/run/lock/runner-fleet-mutation.lock".f"#)
    );
    assert!(nixos_prereqs.contains(r#"mode = "0644";"#));
    assert!(!nixos_prereqs.contains(r#""f /run/lock/runner-fleet-mutation.lock"#));

    // 4. Windows mutation lock uses machine-wide ProgramData / CommonApplicationData,
    //    never per-user LOCALAPPDATA or TEMP.
    let inventory = example_inventory();
    let win_host = inventory.find_host("windows").unwrap();
    let (win_cmds, win_remote) = recording_remote();
    win_remote
        .restart(win_host, &win_host.runners[0], RunnerRole::Declared, &Transient::NONE)
        .unwrap();
    let win_script = decoded(&win_cmds);
    assert!(win_script.contains("$env:ProgramData"), "{win_script}");
    assert!(win_script.contains("CommonApplicationData"), "{win_script}");
    assert!(!win_script.contains("$env:LOCALAPPDATA"), "{win_script}");
}

/// Runs the POSIX probe against a fake runner folder. The fake listener records that it ran.
#[cfg(unix)]
fn probe_fake_runner(deps_json: Option<&str>) -> (Option<String>, bool) {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let root = tempfile::tempdir().unwrap();
    let mut host = example_inventory().find_host("linux-canary").unwrap().clone();
    host.root = root.path().to_string_lossy().into_owned();
    host.runners.truncate(1);
    let runner = host.runners[0].clone();
    let bin = std::path::Path::new(&host.runner_path(&runner)).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("../.runner"), "{}").unwrap();
    let marker = root.path().join("listener-ran");
    let listener = bin.join("Runner.Listener");
    std::fs::write(
        &listener,
        format!("#!/bin/sh\ntouch '{}'\necho 9.9.9\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&listener, std::fs::Permissions::from_mode(0o755)).unwrap();
    if let Some(deps) = deps_json {
        std::fs::write(bin.join("Runner.Listener.deps.json"), deps).unwrap();
    }

    let mut child = Command::new("bash")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), probe_script(&host).as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    let rows = parse_posix_probe(&String::from_utf8(output.stdout).unwrap()).unwrap();
    (rows[&runner.name].version.clone(), marker.exists())
}

#[cfg(unix)]
#[test]
fn posix_probe_reads_the_version_without_starting_the_listener() {
    let deps = r#"{"targets":{".NETCoreApp,Version=v8.0":{"Runner.Listener/2.338.2":{"dependencies":{}}}},
"libraries":{"Runner.Listener/2.338.2":{"type":"project"}}}"#;
    assert_eq!(probe_fake_runner(Some(deps)), (Some("2.338.2".into()), false));
}

#[cfg(unix)]
#[test]
fn posix_probe_falls_back_to_the_listener_without_a_deps_file() {
    let (version, ran) = probe_fake_runner(None);
    assert_eq!(version.as_deref().map(str::trim), Some("9.9.9"));
    assert!(ran);
}

/// The machine account can't read another account's runner directory, so launchd's system domain
/// answers for it. `launchctl print` lists an endpoint's `state = active` after the service's own.
#[cfg(unix)]
#[test]
fn a_system_service_probe_reads_launchd_and_not_the_directory() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let launchctl = directory.path().join("launchctl");
    let path = format!("{}:{}", directory.path().display(), std::env::var("PATH").unwrap());
    let host = watched_inventory().find_host("test").unwrap().clone();
    for (printed, code, expected) in [
        ("\tstate = running\n\t\tstate = active", 0, (true, "active")),
        ("\tstate = not running\n\t\tstate = running", 0, (true, "inactive")),
        ("\tstate = spawn scheduled", 0, (true, "inactive")),
        ("no state line", 0, (true, "unknown")),
        ("", 1, (true, "unknown")),
        ("", 127, (true, "unknown")),
        ("", 113, (false, "missing")),
    ] {
        std::fs::write(
            &launchctl,
            format!(
                "#!/bin/sh\n[ \"$1 $2\" = 'print system/com.example.cad' ] || exit 99\nprintf '%s\\n' '{printed}'\nexit {code}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = std::process::Command::new("/bin/bash")
            .args(["-c", &probe_script(&host)])
            .env("PATH", &path)
            .env("HOME", directory.path())
            .output()
            .unwrap();
        let rows = parse_posix_probe(&String::from_utf8(output.stdout).unwrap()).unwrap();
        let row = &rows["ci-01"];
        assert_eq!((row.configured, row.service_state.as_str()), expected, "{printed:?}");
        assert_eq!(row.path, "/Users/ci/actions-runners/cad/actions-runner");
        assert_eq!(row.version, None);
        assert!(rows.contains_key("test-01"));
    }
}
