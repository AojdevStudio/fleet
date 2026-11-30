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

#[cfg(unix)]
#[test]
fn worker_mutation_lock_blocks_retry_while_disconnected_worker_still_runs() {
    use std::io::Write as _;
    use std::process::Stdio;
    use std::time::Instant;

    let worker_home = tempfile::tempdir().unwrap();
    let started = worker_home.path().join("started");
    let completed = worker_home.path().join("completed");

    // Simulate worker #1 continuing its mutation on the remote host after the local SSH
    // connection timed out and released local change.lock.
    let worker1_script = format!(
        "{}\nprintf started > '{}'\nsleep 0.6\nprintf completed > '{}'\n",
        super::super::remote::POSIX_MUTATION_LOCK_SH,
        started.display(),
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
    let retry_script = format!("{}\necho RETRY_OK\n", super::super::remote::POSIX_MUTATION_LOCK_SH);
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
    assert!(
        !completed.exists(),
        "worker 1 should still be running when retry 2 was blocked"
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
