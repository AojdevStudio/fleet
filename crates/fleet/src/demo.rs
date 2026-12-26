//! Demo dataset. Built as raw config + observations and passed through the
//! same `derive` as live data, so demo mode exercises the real pipeline.
//! Everything here is fictional (`acme-demo`, `*.demo.ts.net`); the view
//! is marked `DataSource::Demo` and the UI labels it as demo data.

use crate::desired::model::LocalRunner;
use crate::machine::{DiskStats, MachineReport, OsFamily};
use chrono::{DateTime, Duration, Utc};

use crate::model::*;

const ORG: &str = "acme-demo";

/// The demo `FleetView` at a fixed time, as the JSON in `src/fixtures/demo-fleet.json`.
/// The frontend tests and the browser preview read that file, so `tests/demo_fixture.rs`
/// fails when it no longer matches this.
pub fn fixture_json() -> String {
    use chrono::TimeZone;
    let now = Utc
        .with_ymd_and_hms(2026, 10, 3, 12, 0, 0)
        .single()
        .expect("a valid fixed time");
    let (config, obs) = dataset(now);
    let view = crate::derive::derive(
        &config,
        &obs,
        &crate::demo_desired::plan_inputs(now),
        now,
        DataSource::Demo,
    );
    let json = serde_json::to_string_pretty(&view).expect("a FleetView always serializes");
    format!("{json}\n")
}

pub fn dataset(now: DateTime<Utc>) -> (AppConfig, Observations) {
    let ago = |s: i64| now - Duration::seconds(s);
    let added = now - Duration::days(12);

    let config = AppConfig {
        desktop_notifications: false,
        orgs: vec![OrgConfig {
            login: ORG.into(),
            api_base: default_api_base(),
            repo_scope: RepoScope::Recent { max_repos: 20 },
            added_at: added,
            auth: OrgAuth::GhCli,
            kind: Default::default(),
        }],
        demo_mode: true,
        see_through: Default::default(),
        local_api: true,
        inventory_path: None,
        slopalytics_url: None,
        t3_project: None,
        broker: None,
        machine_preferences: Default::default(),
    };

    let peers = vec![
        peer("nStudio", "studio", "macOS", true, None),
        peer("nMini", "mac-mini-02", "macOS", true, None),
        peer("nLinux", "build-linux-01", "linux", true, None),
        peer("nWin", "win-builder", "windows", false, Some(ago(3 * 3600))),
        peer("nNew", "mac-mini-03", "macOS", true, None),
        peer("nSpare", "spare-ubuntu", "linux", true, None),
        peer("nLaptop", "dev-laptop", "macOS", true, None),
        peer("nNas", "home-nas", "linux", true, None),
        peer("nPhone", "iphone", "iOS", true, None),
        peer("nNode", "pve-01", "linux", true, None),
        peer("nVps", "dev-box", "linux", true, None),
        peer("nStorage", "storage-01", "linux", true, None),
        peer("nCiVm", "ci-vm-01", "linux", true, None),
    ];

    let gh_runners = vec![
        gh(101, "studio-1", true, &["self-hosted", "macOS", "ARM64", "xcode-16"]),
        gh(102, "studio-2", false, &["self-hosted", "macOS", "ARM64", "xcode-16"]),
        gh(201, "mini-02", true, &["self-hosted", "macOS", "ARM64"]),
        gh(301, "linux-01-a", false, &["self-hosted", "Linux", "X64", "docker"]),
        // Registered to one repository, so other repositories' jobs can't use it.
        GhRunner {
            repository: Some("acme-demo/infra".into()),
            ..gh(
                302,
                "linux-01-b",
                false,
                &["self-hosted", "Linux", "X64", "docker", "dependabot"],
            )
        },
        offline(gh(401, "win-builder", false, &["self-hosted", "Windows", "X64"])),
        gh(501, "cloud-gpu-1", false, &["self-hosted", "Linux", "X64", "gpu"]),
        // One-job runners in runner-up places, linked to their place by name.
        gh(
            601,
            "runner-up-ci-linux-1-1795573483",
            true,
            &["self-hosted", "Linux", "central-linux"],
        ),
        gh(
            602,
            "runner-up-ci-kvm-1-1795573490",
            false,
            &["self-hosted", "Linux", "central-linux-kvm"],
        ),
    ];

    let jobs = vec![
        job(
            9001,
            101,
            "build (macOS)",
            "Release",
            "acme-demo/ios-app",
            "in_progress",
            &["self-hosted", "macOS", "xcode-16"],
            Some(ago(47 * 60 + 12)),
            ago(48 * 60),
        ),
        job(
            9002,
            201,
            "test-unit",
            "CI",
            "acme-demo/web",
            "in_progress",
            &["self-hosted", "macOS"],
            Some(ago(3 * 60 + 5)),
            ago(4 * 60),
        ),
        job(
            9003,
            0,
            "ui-tests",
            "CI",
            "acme-demo/ios-app",
            "queued",
            &["self-hosted", "macOS", "xcode-16"],
            None,
            ago(2 * 60 + 30),
        ),
        job(
            9004,
            0,
            "train-small",
            "Nightly",
            "acme-demo/ml",
            "queued",
            &["self-hosted", "gpu", "a100"],
            None,
            ago(26 * 60),
        ),
        job(
            9005,
            0,
            "lint",
            "CI",
            "acme-demo/web",
            "queued",
            &["ubuntu-latest"],
            None,
            ago(20),
        ),
        job(
            9006,
            0,
            "integration",
            "CI",
            "acme-demo/infra",
            "queued",
            &["self-hosted", "Linux", "docker"],
            None,
            ago(6 * 60 + 40),
        ),
        job(
            9007,
            0,
            "Dependabot",
            "Dependabot Updates",
            "acme-demo/web",
            "queued",
            &["dependabot"],
            None,
            ago(18 * 3600 + 12 * 60),
        ),
        job(
            9008,
            0,
            "package (windows)",
            "Release",
            "acme-demo/desktop",
            "queued",
            &["self-hosted", "Windows"],
            None,
            ago(14 * 60),
        ),
        job(
            9009,
            0,
            "migrate-check",
            "Deploy",
            "acme-demo/infra",
            "queued",
            &["self-hosted", "Linux", "X64"],
            None,
            ago(52 * 60),
        ),
        job(
            9010,
            601,
            "test / linux",
            "CI",
            "acme-demo/web",
            "in_progress",
            &["self-hosted", "central-linux"],
            Some(ago(6 * 60 + 20)),
            ago(7 * 60),
        ),
        // Two pool jobs the coordinator never heard of, though a place is free.
        job(
            9011,
            0,
            "package",
            "Release",
            "acme-demo/desktop",
            "queued",
            &["central-linux"],
            None,
            ago(24 * 60),
        ),
        job(
            9012,
            0,
            "release notes",
            "Release",
            "acme-demo/desktop",
            "queued",
            &["central-linux"],
            None,
            ago(24 * 60),
        ),
    ];
    let jobs: Vec<GhJob> = jobs.into_iter().map(on_pull_request).collect();

    let mut obs = Observations {
        tailscale: Polled::read(Timed::new(
            ago(4),
            TailnetSnapshot {
                self_node_id: Some("nLaptop".into()),
                self_names: Default::default(),
                local_online: Some(true),
                tailnet_name: Some("demo.ts.net".into()),
                magic_dns: true,
                peers,
            },
        )),
        pools: {
            let mut pools = crate::model::PoolsObservation::new(crate::desired::model::RunnerUp {
                host: "mac-mini-03".into(),
                config: "~/.config/runner-up/config.json".into(),
                program: "runner-up".into(),
                tart_host: None,
                pools: Vec::new(),
            });
            for at in [ago(90), ago(30)] {
                let read = crate::runner_up::parse_read(&crate::runner_up::fixture::output(), None);
                pools.record(Ok(Timed::new(at, read.expect("the runner-up fixture parses"))));
            }
            Some(pools)
        },
        slopalytics: Polled::read(Timed::new(ago(40), pr_evidence(now))),
        broker: {
            let setting =
                crate::broker::BrokerSetting::parse("https://fleet.demo.example:7480", "~/.config/fleet/token")
                    .expect("the demo broker setting parses")
                    .expect("the demo broker setting is set");
            let mut reads = crate::broker::BrokerReads::new(Some(setting));
            let (revision, _, _) = reads.next_read().expect("a saved setting has a read");
            reads.land(revision, Ok(Timed::new(ago(4), broker_board(now))));
            reads
        },
        ..Default::default()
    };
    let scan = Timed::new(
        ago(21),
        JobScan {
            started_at: ago(23),
            repos_scanned: vec![
                "ios-app".into(),
                "web".into(),
                "ml".into(),
                "infra".into(),
                "desktop".into(),
            ],
            repos_without_workflows: vec!["notes-meta".into()],
            truncated: false,
            issues: Vec::new(),
            jobs,
        },
    );
    obs.set_jobs(ORG, Ok(scan));
    let acme = obs.github.entry(ORG.into()).or_default();
    acme.rate_limit = Some(RateLimit {
        limit: 5000,
        remaining: 4712,
        resets_at: Some(now + Duration::minutes(38)),
    });
    // An earlier runner poll saw the same list, so its idle runners were idle before the job scan.
    acme.set_runners(Ok(Timed::new(ago(29), gh_runners.clone())));
    acme.set_runners(Ok(Timed::new(ago(9), gh_runners)));

    let inventory = crate::demo_desired::inventory();
    let snapshot = crate::demo_desired::snapshot();
    for (id, os, cpu, memory, disk, age, error) in [
        ("studio", OsFamily::Macos, 38.5, (64, 21), (994, 312), 6, None),
        ("mac-mini-02", OsFamily::Macos, 71.0, (16, 3), (245, 14), 4, None),
        ("dev-laptop", OsFamily::Macos, 22.0, (36, 15), (994, 410), 3, None),
        ("pve-01", OsFamily::Linux, 18.0, (256, 141), (3800, 2100), 5, None),
        ("dev-box", OsFamily::Linux, 46.0, (64, 30), (1000, 620), 4, None),
        ("storage-01", OsFamily::Linux, 6.0, (32, 25), (16000, 9400), 7, None),
        ("ci-vm-01", OsFamily::Linux, 31.0, (16, 9), (200, 120), 5, None),
        (
            "build-linux-01",
            OsFamily::Linux,
            12.0,
            (128, 96),
            (1800, 1250),
            360,
            Some("SSH connection timed out."),
        ),
        (
            "win-builder",
            OsFamily::Windows,
            4.0,
            (32, 22),
            (512, 140),
            10800,
            Some("Host unreachable."),
        ),
    ] {
        let host = inventory.find_host(id).expect("demo host exists");
        let mut runners = std::collections::BTreeMap::new();
        for r in &host.runners {
            if let Some(local) = snapshot.local.get(&r.name) {
                runners.insert(r.name.clone(), local.clone());
            } else if id == "win-builder" {
                runners.insert(
                    r.name.clone(),
                    LocalRunner::new(&r.name, &host.runner_path(r), true, "running", Some("2.329.0")),
                );
            }
            if let Some(old) = &r.replaces
                && let Some(local) = snapshot.local.get(&old.name)
            {
                runners.insert(old.name.clone(), local.clone());
            }
        }
        let mut machine = report(os, cpu, memory, disk, runners);
        if id == "dev-laptop" {
            machine.cirro = crate::recording::CirroFact::NotInstalled;
        }
        let mut read = Polled::read(Timed::new(ago(age), machine));
        if let Some(message) = error {
            read.record(Err(Timed::new(ago(5), message.into())));
        }
        obs.machines.insert(
            inventory_machine_key(id),
            MachineObservation {
                target: host.clone(),
                report: read,
            },
        );
    }
    obs.machines.insert(
        inventory_machine_key("mac-mini-03"),
        MachineObservation {
            target: inventory.find_host("mac-mini-03").expect("demo host").clone(),
            report: {
                let mut read = Polled::default();
                read.record(Err(Timed::new(
                    ago(5),
                    "SSH permission denied. Check the host's SSH login and tailnet access.".into(),
                )));
                read
            },
        },
    );
    (config, obs)
}

fn peer(id: &str, host: &str, os: &str, online: bool, last_seen: Option<DateTime<Utc>>) -> TailnetPeer {
    TailnetPeer {
        node_id: id.into(),
        hostname: host.into(),
        dns_name: Some(format!("{host}.demo.ts.net")),
        os: os.into(),
        ips: vec!["100.64.0.0".into()],
        online,
        last_seen,
        tags: vec![],
        ssh_host_keys: if os == "linux" {
            vec!["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDemoHostKeyForPreviewOnly".into()]
        } else {
            vec![]
        },
    }
}

fn gh(id: u64, name: &str, busy: bool, labels: &[&str]) -> GhRunner {
    GhRunner {
        id,
        name: name.into(),
        os: if labels.contains(&"macOS") {
            "macOS".into()
        } else if labels.contains(&"Windows") {
            "Windows".into()
        } else {
            "Linux".into()
        },
        status: "online".into(),
        busy,
        labels: labels.iter().map(ToString::to_string).collect(),
        ephemeral: Some(false),
        version: Some("2.329.0".into()),
        runner_group_id: Some(1),
        repository: None,
    }
}

fn offline(mut r: GhRunner) -> GhRunner {
    r.status = "offline".into();
    r
}

#[expect(
    clippy::too_many_arguments,
    reason = "demo fixture builder; a struct would only rename the arguments"
)]
fn job(
    id: u64,
    runner: u64,
    name: &str,
    workflow: &str,
    repo: &str,
    status: &str,
    labels: &[&str],
    started: Option<DateTime<Utc>>,
    created: DateTime<Utc>,
) -> GhJob {
    GhJob {
        id,
        run_id: id * 10,
        repo: repo.into(),
        name: name.into(),
        workflow_name: Some(workflow.into()),
        status: status.into(),
        labels: labels.iter().map(ToString::to_string).collect(),
        runner_id: (runner != 0).then_some(runner),
        runner_name: None,
        created_at: Some(created),
        started_at: started,
        html_url: Some(format!("https://github.com/{repo}/actions/runs/{}/job/{id}", id * 10)),
        head_branch: Some("main".into()),
        pull_request: JobPullRequest::None,
    }
}

/// Puts some demo jobs on an open pull request, three of them with the priority label.
fn on_pull_request(job: GhJob) -> GhJob {
    let (branch, number, prioritized) = match job.id {
        9002 | 9010 => ("fix-checkout", 482, true),
        9003 => ("snapshot-tests", 311, false),
        9006 => ("bump-terraform", 77, true),
        _ => return job,
    };
    GhJob {
        head_branch: Some(branch.into()),
        pull_request: JobPullRequest::Open { number, prioritized },
        ..job
    }
}

/// A Slopalytics read for the demo machines' Recording rows: proof on one machine, a stale
/// report with a failed attempt on another, no UI pull requests on a third, and a usage report
/// Slopalytics never read on the MacBook.
fn pr_evidence(now: DateTime<Utc>) -> crate::recording::PrEvidence {
    let at = |s: i64| (now - Duration::seconds(s)).to_rfc3339();
    let machine = |key: crate::recording::SlopalyticsMachine| {
        let (scanned, stale, attempt) = match key {
            crate::recording::SlopalyticsMachine::Macmini => (
                Some(at(600)),
                false,
                serde_json::json!({ "attempt": "d1", "at": at(3 * 3600), "tool": "cirro", "purpose": "test",
                    "step": "share", "result": "succeeded", "error": null, "reviewed": true }),
            ),
            crate::recording::SlopalyticsMachine::AojdevmacM5 => (
                Some(at(5 * 3600)),
                true,
                serde_json::json!({ "attempt": "d2", "at": at(6 * 3600), "tool": "cirro", "purpose": "demo",
                    "step": "capture", "result": "failed", "error": "screen recording permission", "reviewed": false }),
            ),
            crate::recording::SlopalyticsMachine::Macbook => (None, true, serde_json::Value::Null),
            _ => (Some(at(900)), false, serde_json::Value::Null),
        };
        serde_json::json!({ "machine": key.as_str(), "scannedAt": scanned, "stale": stale, "lastAttempt": attempt,
            "attempts": { "total": 0, "succeeded": 0, "failed": 0, "rejected": 0 } })
    };
    let body = serde_json::json!({
        "schema": crate::recording::API_SCHEMA,
        "generatedAt": at(40),
        "windowDays": 30,
        "machines": crate::recording::SlopalyticsMachine::ALL.map(machine),
        "evidence": {
            "attributedAt": at(900),
            "attributionStale": false,
            "byMachine": [
                { "machine": "macmini", "uiPrs": 5, "withProof": 4, "unverified": 1 },
                { "machine": "aojdevlinux", "uiPrs": 3, "withProof": 1, "unverified": 0 },
                { "machine": "unknown", "uiPrs": 2, "withProof": 0, "unverified": 0 },
            ],
        },
    });
    crate::recording::parse_pr_evidence(body.to_string().as_bytes()).expect("the demo PR evidence parses")
}

fn report(
    os: OsFamily,
    cpu: f32,
    mem_gb: (u64, u64),
    disk_gb: (u64, u64),
    runners: std::collections::BTreeMap<String, LocalRunner>,
) -> MachineReport {
    const GB: u64 = 1_000_000_000;
    MachineReport {
        os,
        os_version: Some(match os {
            OsFamily::Macos => "macOS 15.6".into(),
            OsFamily::Linux => "Ubuntu 24.04".into(),
            OsFamily::Windows => "Windows Server 2022".into(),
            OsFamily::Other => "Unknown".into(),
        }),
        uptime_secs: Some(9 * 86400 + 4 * 3600),
        boot_id: Some("demo-boot-session".into()),
        cpu_percent: Some(cpu),
        logical_cores: Some(12),
        load_average: Some([f64::from(cpu) / 10.0, f64::from(cpu) / 12.0, f64::from(cpu) / 14.0]),
        memory_total_bytes: Some(mem_gb.0 * GB),
        memory_available_bytes: Some(mem_gb.1 * GB),
        disks: vec![DiskStats {
            mount_point: if os == OsFamily::Windows {
                "C:\\".into()
            } else {
                "/".into()
            },
            total_bytes: disk_gb.0 * GB,
            available_bytes: disk_gb.1 * GB,
        }],
        runners,
        warnings: vec![],
        cirro: crate::recording::CirroFact::Installed("0.4.0 (5ca1ab1e0ddba11c0ffee0a11ba5eba11deadbee)".into()),
        diagnostics: [
            ("identity", "ci"),
            ("architecture", "arm64"),
            (
                "tailscale_cli",
                if os == OsFamily::Windows {
                    "C:\\Program Files\\Tailscale\\tailscale.exe"
                } else {
                    "/usr/local/bin/tailscale"
                },
            ),
            (
                "tailscale_install",
                if os == OsFamily::Windows {
                    "windows"
                } else {
                    "cli-daemon"
                },
            ),
            ("tailscale_version", "1.90.0"),
            ("tailscale_backend", "Running"),
            ("tailscale_ssh", if os == OsFamily::Windows { "false" } else { "true" }),
            ("tailscale_unattended", "true"),
            (
                "tailscale_startup",
                if os == OsFamily::Windows { "Auto" } else { "enabled" },
            ),
            ("ac_sleep", "0"),
            ("ac_displaysleep", "10"),
            ("ac_autorestart", "1"),
            ("ac_womp", "1"),
            ("console_user", "ci"),
            ("target_sleep", "masked"),
            ("idle_action", "ignore"),
            ("ac_hibernate", "0"),
            ("ac_lid", "0"),
            ("ac_standby_network", "2"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect(),
    }
}

/// Findings the demo shows as cleared, so the Cleared list has an entry: issue ID to fingerprint.
pub(crate) fn cleared_issues() -> std::collections::BTreeMap<String, String> {
    [("ts:nWin:check".to_owned(), "unreachable".to_owned())].into()
}

/// The Fleet broker's board as it would send it: two held requests, one waiting, one finished, one
/// that ran on its caller's own machine and one withdrawn, on three fictional environments.
fn broker_board(now: DateTime<Utc>) -> fleet_sched::core::board::Board {
    let ms = |secs: i64| (now - Duration::seconds(secs)).timestamp_millis();
    let environment = |limit: u32| serde_json::json!({ "limit": limit, "protect_cores": 2, "protect_mb": 3000, "projects": ["example.org/team/api", "example.org/team/web"] });
    let request = |key: &str,
                   project: &str,
                   model: &str,
                   state: &str,
                   environment: Option<&str>,
                   secs: i64,
                   verdicts: serde_json::Value| {
        serde_json::json!({ "key": key, "project": project, "model": model, "state": state, "environment": environment,
            "decided_ms": ms(secs), "verdicts": verdicts })
    };
    let (api, web, alpha, beta) = (
        "example.org/team/api",
        "example.org/team/web",
        "demo/model-alpha",
        "demo/model-beta",
    );
    serde_json::from_value(serde_json::json!({
        "now_ms": ms(4),
        "policy": {
            "cores_per_thread": 2,
            "mb_per_thread": 2000,
            "hosts": {
                "dev-box": { "limit": 2, "environments": { "env-dev-box": environment(2) } },
                "mac-mini-02": { "limit": 2, "environments": { "env-mini-02": environment(2) } },
                "studio": { "limit": 3, "environments": { "env-studio": environment(3) } },
            },
        },
        "holds": { "parent-2a77/research-1": "env-mini-02", "parent-6c20/review-1": "env-studio" },
        "providers": [{ "provider": "demo", "limit": null, "holds": 2 }],
        "totals": { "requests": 6, "waiting": 1, "held": 2, "finished": 1, "withdrawn": 1, "ran_locally": 1, "future_dated": 0 },
        "requests": [
            request("parent-b7e3/review-2", api, beta, "waiting", None, 9,
                serde_json::json!({ "env-dev-box": "no_project", "env-mini-02": "host_full", "env-studio": "busy" })),
            request("parent-6c20/review-1", web, alpha, "held", Some("env-studio"), 120,
                serde_json::json!({ "env-dev-box": "cpu", "env-mini-02": { "free": 1 }, "env-studio": { "free": 2 } })),
            request("parent-2a77/research-1", api, alpha, "held", Some("env-mini-02"), 300,
                serde_json::json!({ "env-dev-box": "memory", "env-mini-02": { "free": 2 }, "env-studio": { "free": 1 } })),
            request("parent-91c4/review-2", web, beta, "finished", Some("env-studio"), 2400,
                serde_json::json!({ "env-dev-box": { "free": 1 }, "env-mini-02": "stale", "env-studio": { "free": 3 } })),
            request("parent-3d55/research-2", api, beta, "ran_locally", Some("env-dev-box"), 3000,
                serde_json::json!({ "env-dev-box": { "free": 2 }, "env-mini-02": { "free": 1 }, "env-studio": "busy" })),
            request("parent-1f08/review-1", web, alpha, "withdrawn", Some("env-mini-02"), 3900,
                serde_json::json!({ "env-dev-box": "restricted", "env-mini-02": { "free": 2 }, "env-studio": "missing" })),
        ],
    }))
    .expect("the demo broker board parses")
}
