use super::*;
use crate::machine::parse_inspection;

/// A demo inventory host on `os`, with no runners to probe.
fn host_on(os: &str) -> Host {
    let platform = match os {
        "macos" => "darwin-arm64",
        "linux" => "linux-x64",
        _ => "windows-x64",
    };
    let mut host = crate::demo_desired::inventory()
        .hosts
        .into_iter()
        .find(|h| h.platform.as_str() == platform)
        .unwrap();
    host.runners.clear();
    host
}

fn report(os: &str, facts: &[(&str, &str)]) -> MachineReport {
    let mut report = parse_inspection(&host_on(os), &format!("RFM\tos\t{os}\nRFM_END\nRFM_RUNNERS\n")).unwrap();
    report.diagnostics = facts.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    report
}

fn check<'a>(checks: &'a [MachineDiagnostic], id: &str) -> &'a MachineDiagnostic {
    checks.iter().find(|c| c.id == id).unwrap()
}

#[test]
fn sleep_ssh_and_startup_distinguish_unknown_disabled_and_unsupported() {
    let mac = evaluate(
        &report(
            "macos",
            &[
                ("tailscale_install", "mac-app-store"),
                ("tailscale_ssh", "false"),
                ("ac_sleep", "0"),
            ],
        ),
        None,
    );
    assert_eq!(
        (
            check(&mac, "tailscale-ssh").status,
            check(&mac, "tailscale-ssh").value.as_str()
        ),
        (DiagnosticStatus::Info, "Not supported")
    );
    assert_eq!(check(&mac, "power-sleep").status, DiagnosticStatus::Pass);
    let unknown = evaluate(&report("macos", &[("ac_sleep", "oops")]), None);
    for id in ["tailscale-install", "tailscale-ssh", "power-sleep"] {
        assert_eq!(check(&unknown, id).status, DiagnosticStatus::Unknown);
    }
    let windows = evaluate(
        &report(
            "windows",
            &[
                ("tailscale_unattended", "false"),
                ("ac_sleep", "900"),
                ("ac_displaysleep", "60"),
            ],
        ),
        None,
    );
    assert_eq!(check(&windows, "tailscale-ssh").value, "Not supported");
    assert_eq!(check(&windows, "tailscale-unattended").status, DiagnosticStatus::Warn);
    assert_eq!(check(&windows, "power-sleep").status, DiagnosticStatus::Warn);
    assert_eq!(check(&windows, "power-displaysleep").status, DiagnosticStatus::Info);
}

#[test]
fn unmasked_linux_targets_do_not_claim_the_machine_will_sleep() {
    let linux = evaluate(
        &report("linux", &[("target_sleep", "static"), ("idle_action", "ignore")]),
        None,
    );
    assert_eq!(
        check(&linux, "power-sleep").status,
        DiagnosticStatus::Unknown,
        "four targets unread"
    );
    assert_eq!(check(&linux, "power-idle").status, DiagnosticStatus::Pass);
    let masked = evaluate(
        &report("linux", &[("target_sleep", "masked"), ("idle_action", "suspend")]),
        None,
    );
    assert_eq!(check(&masked, "power-sleep").status, DiagnosticStatus::Pass);
    assert_eq!(check(&masked, "power-idle").status, DiagnosticStatus::Info);
}

#[test]
fn runner_checks_use_actual_services_and_exclude_decommissioned_runners() {
    let inventory = crate::demo_desired::inventory();
    let mut host = inventory.find_host("mac-mini-02").unwrap().clone();
    let mut report = report("macos", &[]);
    report.runners.insert(
        host.runners[0].name.clone(),
        crate::desired::model::LocalRunner::new(&host.runners[0].name, "/runners/a", true, "inactive", Some("2.329.0")),
    );
    let checks = evaluate(&report, Some(&host));
    assert_eq!(
        check(&checks, &format!("runner:{}", host.runners[0].name)).status,
        DiagnosticStatus::Warn
    );
    host.runners[0].decommission = true;
    assert!(
        evaluate(&report, Some(&host))
            .iter()
            .all(|c| c.group != DiagnosticGroup::Runners)
    );
    assert!(
        evaluate(&report, None)
            .iter()
            .all(|c| c.group != DiagnosticGroup::Runners)
    );
}

#[test]
fn incomplete_diagnostics_do_not_replace_unknown_with_partial_success() {
    for (end, expected) in [("", false), ("RFM\tdiag:complete\t1\n", true)] {
        let report = parse_inspection(
            &host_on("linux"),
            &format!("RFM\tos\tlinux\nRFM_END\nRFM\tdiag:tailscale_ssh\ttrue\n{end}RFM_RUNNERS\n"),
        )
        .unwrap();
        assert_eq!(report.diagnostics.contains_key("tailscale_ssh"), expected);
    }
}

#[cfg(unix)]
#[test]
fn posix_collection_reads_fake_macos_and_linux_without_emitting_private_preferences() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let fake = r#"#!/bin/sh
case "${0##*/}" in
  uname) if [ "$1" = -s ]; then printf '%s\n' "$TEST_OS"; else echo arm64; fi ;;
  id) echo builder ;;
  ps) echo /usr/local/bin/tailscaled ;;
  stat) echo builder ;;
  pmset) printf 'Battery Power:\n sleep 5\nAC Power:\n sleep 0\n displaysleep 10\n autorestart 1\n womp 0\n' ;;
  systemctl) case "$2" in tailscaled.service) echo enabled ;; *) echo masked ;; esac ;;
  systemd-analyze) printf '[Login]\nIdleAction=ignore\n# override\nIdleAction=suspend\n' ;;
  tailscale) if [ "$1" = debug ]; then
    printf '{\n  "RunSSH": true,\n  "Persist": {"PrivateNodeKey": "DO_NOT_EXPORT"}\n}\n'
  else
    cat "$TEST_STATUS"
  fi ;;
esac
"#;
    for name in [
        "uname",
        "id",
        "ps",
        "stat",
        "pmset",
        "systemctl",
        "systemd-analyze",
        "tailscale",
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, fake).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // `tailscale status --json` layout: two-space indent, Self before Peer, and peers that share
    // a hostname. Only Self's own top-level ID and DNSName may be read.
    let status = dir.path().join("status.json");
    std::fs::write(
        &status,
        r#"{
  "Version": "1.90.0",
  "BackendState": "Running",
  "TailscaleIPs": [
    "100.64.0.7"
  ],
  "Self": {
    "PublicKey": "nodekey:self",
    "HostName": "box (4)",
    "CapMap": {
      "https://tailscale.com/cap/x": [
        {
          "ID": "nNested",
          "DNSName": "nested.example.ts.net."
        }
      ]
    },
    "ID": "nSelfBox4",
    "DNSName": "box-4.example.ts.net.",
    "Online": true
  },
  "MagicDNSSuffix": "example.ts.net",
  "Peer": {
    "nodekey:a": {
      "ID": "nOldBox",
      "HostName": "box",
      "DNSName": "box.example.ts.net."
    },
    "nodekey:b": {
      "ID": "nBoxRex",
      "HostName": "box-rex",
      "DNSName": "box-rex.example.ts.net."
    }
  }
}
"#,
    )
    .unwrap();
    for os in ["Darwin", "Linux"] {
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(include_str!("../scripts/machine-diagnostics.sh"))
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .env("TEST_OS", os)
            .env("TEST_STATUS", &status)
            .output()
            .unwrap();
        assert!(output.status.success());
        let output = String::from_utf8(output.stdout).unwrap();
        assert!(!output.contains("DO_NOT_EXPORT"));
        let family = if os == "Darwin" { "macos" } else { "linux" };
        let report = parse_inspection(
            &host_on(family),
            &format!("RFM\tos\t{family}\nRFM_END\n{output}RFM_RUNNERS\n"),
        )
        .unwrap();
        assert_eq!(report.diagnostics["tailscale_ssh"], "true");
        assert_eq!(report.diagnostics["tailscale_version"], "1.90.0");
        assert_eq!(report.diagnostics["tailscale_node_id"], "nSelfBox4");
        assert_eq!(report.diagnostics["tailscale_dns_name"], "box-4.example.ts.net");
        assert_eq!(report.diagnostics["identity"], "builder");
        if os == "Darwin" {
            assert_eq!(report.diagnostics["ac_sleep"], "0");
            assert_eq!(report.diagnostics["battery_sleep"], "5");
        } else {
            assert_eq!(report.diagnostics["target_sleep"], "masked");
            assert_eq!(report.diagnostics["idle_action"], "suspend");
        }
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

    /// Unknown means the read failed. A fact the platform read but can't report, such as
    /// systemd's static sleep targets or a Mac model without auto-restart, is information.
    #[test]
    fn a_check_is_unknown_only_when_its_read_failed(
        targets in proptest::collection::vec(
            proptest::option::of(proptest::sample::select(vec!["static", "enabled", "disabled", "masked", "masked-runtime", "indirect"])),
            5,
        ),
        pmset_read in proptest::bool::ANY,
        autorestart in proptest::option::of(proptest::sample::select(vec!["0", "1"])),
        womp in proptest::option::of(proptest::sample::select(vec!["0", "1"])),
        idle in proptest::sample::select(vec!["ignore", "suspend", "poweroff", "lock"]),
    ) {
        let names = ["sleep", "suspend", "hibernate", "hybrid-sleep", "suspend-then-hibernate"];
        let keys: Vec<String> = names.iter().map(|t| format!("target_{t}")).collect();
        let mut facts: Vec<(&str, &str)> = keys.iter().zip(&targets).filter_map(|(k, v)| v.map(|v| (k.as_str(), v))).collect();
        facts.push(("idle_action", idle));
        let linux = evaluate(&report("linux", &facts), None);
        let sleep = check(&linux, "power-sleep");
        // A masked sleep.target blocks every kind of sleep, so the other targets don't matter then.
        let masked = |t: &Option<&str>| matches!(t, Some("masked" | "masked-runtime"));
        let blocked = masked(&targets[0]) || targets[1..].iter().all(masked);
        proptest::prop_assert_eq!(sleep.status == DiagnosticStatus::Pass, blocked, "{:?}", sleep);
        proptest::prop_assert_eq!(
            sleep.status == DiagnosticStatus::Unknown,
            !blocked && targets.iter().any(Option::is_none),
            "{:?}",
            sleep
        );
        // Blocking sleep never hides an idle action that powers the machine off.
        let idle_warns = check(&linux, "power-idle").status == DiagnosticStatus::Warn;
        proptest::prop_assert_eq!(idle_warns, idle == "poweroff" || (idle == "suspend" && !blocked));

        let mut facts = vec![];
        if pmset_read {
            facts.push(("ac_sleep", "0"));
            facts.extend(autorestart.map(|v| ("ac_autorestart", v)));
            facts.extend(womp.map(|v| ("ac_womp", v)));
        }
        let mac = evaluate(&report("macos", &facts), None);
        for id in ["power-recovery", "power-wake"] {
            proptest::prop_assert_eq!(check(&mac, id).status == DiagnosticStatus::Unknown, !pmset_read, "{:?}", check(&mac, id));
        }
    }
}
