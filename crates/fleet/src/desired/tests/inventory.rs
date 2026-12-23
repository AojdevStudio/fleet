use std::collections::BTreeSet;

use proptest::prelude::*;

use super::super::inventory::load_inventory;
use super::super::model::{HostKind, Platform, ServiceMode};
use super::super::remote::probe_script;
use super::*;

fn arb_platform() -> impl Strategy<Value = Platform> {
    prop::sample::select(vec![
        Platform::DarwinArm64,
        Platform::WindowsArm64,
        Platform::WindowsX64,
        Platform::LinuxX64,
        Platform::LinuxArm64,
    ])
}

fn arb_service_mode() -> impl Strategy<Value = ServiceMode> {
    prop::sample::select(vec![
        ServiceMode::Launchagent,
        ServiceMode::Systemd,
        ServiceMode::WindowsService,
        ServiceMode::WindowsLogon,
    ])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(250))]

    #[test]
    fn valid_platform_host_and_label_exclusions_parse_and_deduplicate(
        platform in arb_platform(),
        mode in arb_service_mode(),
        host_id in "[a-z][a-z0-9-]{0,8}",
        runner_name in "[a-z][a-z0-9-]{0,8}",
        runner_dir in "[a-z][a-z0-9._-]{0,10}",
        extra_host_labels in prop::collection::vec(prop::sample::select(vec!["gpu", "xcode", "tauri", "docker"]), 0..4),
        runner_labels in prop::collection::vec(prop::sample::select(vec!["gpu", "macos-e2e", "ios", "fast"]), 0..4),
        exclude_idx in prop::collection::vec(0usize..4, 0..3),
    ) {
        let cap_label = platform.capability_labels()[0];
        let mut host_labels = vec!["fleet", cap_label];
        host_labels.extend(extra_host_labels);
        let exclude: Vec<&str> = exclude_idx
            .into_iter()
            .filter_map(|i| host_labels.get(i + 1).copied())
            .collect();
        let root = if platform.is_windows() {
            "C:\\\\gh-runners\\\\acme"
        } else {
            "~/gh-runners/acme"
        };
        let service_account = if mode == ServiceMode::WindowsLogon {
            "service_account = \".\\\\builder\"\n"
        } else {
            ""
        };
        let toml_list = |items: &[&str]| {
            items
                .iter()
                .map(|s| format!("\"{s}\""))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let text = inventory_toml(&format!(
            "[[hosts]]\nid = \"{host_id}\"\nplatform = \"{platform}\"\nssh = \"ssh-target\"\nroot = \"{root}\"\n\
             service_mode = \"{mode}\"\n{service_account}labels = [{}]\n\
             runners = [{{ name = \"{runner_name}\", directory = \"{runner_dir}\", labels = [{}], exclude_labels = [{}] }}]\n",
            toml_list(&host_labels),
            toml_list(&runner_labels),
            toml_list(&exclude),
        ));

        let mode_allowed = platform.service_modes().contains(&mode);
        let parsed = load(&text);
        if !mode_allowed {
            prop_assert!(parsed.is_err(), "disallowed service_mode {mode} accepted for {platform}");
            return Ok(());
        }

        let inventory = parsed.unwrap();
        let host = inventory.find_host(&host_id).unwrap();
        let runner = &host.runners[0];
        let sep = if host.is_windows() { "\\" } else { "/" };
        prop_assert_eq!(host.runner_path(runner), format!("{}{sep}{}", host.root, runner.directory));

        let effective = host.labels_for(runner);
        let unique: BTreeSet<&str> = effective.iter().map(String::as_str).collect();
        prop_assert_eq!(effective.len(), unique.len(), "labels_for returned duplicates");
        prop_assert!(effective.iter().any(|l| l == "fleet"));
        for excluded in &exclude {
            prop_assert!(!effective.iter().any(|l| l == excluded));
        }
        for label in host_labels.iter().chain(&runner_labels) {
            if !exclude.contains(label) {
                prop_assert!(effective.iter().any(|l| l == label));
            }
        }
    }

    #[test]
    fn unsafe_runner_directories_are_always_rejected(
        dir in prop_oneof![
            prop::sample::select(vec![".", "..", "../runner-01", "a/..", "/abs", "/", " ", "\t"]).prop_map(str::to_string),
            (
                "[a-z0-9]{1,4}",
                prop::sample::select(vec!["/", "$(id)", ";rm", "`id`", " ", "|", "&", "'", "\t"]),
                "[a-z0-9]{1,4}",
            )
                .prop_map(|(prefix, bad, suffix)| format!("{prefix}{bad}{suffix}")),
        ]
    ) {
        let escaped = dir.replace('\\', "\\\\").replace('"', "\\\"").replace('\t', "\\t");
        let text = base().replace("directory = \"runner-01\"", &format!("directory = \"{escaped}\""));
        prop_assert!(load(&text).is_err(), "unsafe directory accepted: {dir:?}");
    }

    #[test]
    fn windows_duplicate_runner_paths_collide_case_and_slash_insensitively(
        base_dir in "[a-z]{2,6}",
        upper_second in any::<bool>(),
        slash in prop_oneof![Just("/"), Just("\\\\")],
    ) {
        let second = if upper_second { base_dir.to_uppercase() } else { base_dir.clone() };
        let text = inventory_toml(&format!(
            "[[hosts]]\nid = \"win\"\nplatform = \"windows-x64\"\nssh = \"win\"\nroot = \"C:{slash}GH-RUNNERS{slash}acme\"\n\
             service_mode = \"windows-service\"\nlabels = [\"fleet\", \"windows-build\"]\n\
             runners = [\n  {{ name = \"w1\", directory = \"{base_dir}\" }},\n  {{ name = \"w2\", directory = \"{second}\" }},\n]\n"
        ));
        let err = load_err(&text);
        prop_assert!(err.starts_with("duplicate runner path on win:"), "unexpected err: {err}");
    }
}

#[test]
fn linux_arm64_keeps_its_architecture_when_selecting_a_runner() {
    let inventory = load(&EXAMPLE.replace("linux-x64", "linux-arm64")).unwrap();
    let host = inventory.find_host("linux-canary").unwrap();
    assert_eq!(host.platform.runner_asset(), "linux-arm64");
}

#[test]
fn unknown_ssh_transport_is_rejected() {
    let e = load_err(&base().replace("ssh = \"test-host\"", "ssh = \"test-host\"\nssh_transport = \"shell\""));
    assert_eq!(e, "test: ssh_transport must be openssh or tailscale");
}

#[test]
fn example_inventory_has_safe_generated_paths() {
    let inventory = example_inventory();
    // Every runner lives in its own directory under its host's dedicated root.
    for host in &inventory.hosts {
        for runner in &host.runners {
            let sep = if host.is_windows() { "\\" } else { "/" };
            assert_eq!(
                host.runner_path(runner),
                format!("{}{sep}{}", host.root, runner.directory)
            );
        }
    }
    let studio = inventory.find_host("studio").unwrap();
    assert!(
        studio
            .runners
            .iter()
            .all(|r| studio.runner_path(r).starts_with("~/gh-runners/acme/runner-"))
    );
    let windows = inventory.find_host("windows").unwrap();
    assert_eq!(windows.ssh_target.as_deref(), Some("win-builder"));
    assert_eq!(windows.ssh_setting, "win-builder");
    assert_eq!(windows.platform, Platform::WindowsArm64);
    assert_eq!(windows.platform.runner_asset(), "win-arm64");
    assert_eq!(windows.service_account.as_deref(), Some(".\\builder"));
    assert!(windows.labels.contains(&"tauri".into()));
    let legacy = windows.runners[0].replaces.as_ref().unwrap();
    assert_eq!(legacy.name, "old-windows-01");
    assert_eq!(legacy.directory, "C:\\actions-runner");
    assert_eq!(legacy.repository.as_deref(), Some("acme/desktop"));
    let canary = inventory.find_host("linux-canary").unwrap();
    assert_eq!(canary.platform, Platform::LinuxX64);
    assert_eq!(canary.service_mode, ServiceMode::Systemd);
    assert_eq!(canary.runners[0].name, "linux-canary-01");
    assert!(canary.labels.contains(&"linux-experimental".into()));
    assert!(canary.labels.contains(&"arch".into()));
    assert!(!canary.labels.contains(&"linux-build".into()));
}

#[test]
fn environment_parameter_resolves_ssh_without_storing_secret() {
    let text = base().replace("ssh = \"test-host\"", "ssh = \"${TEST_SSH}\"");
    let inventory = parse_inventory(&text, &env(&[("TEST_SSH", "builder@100.1.2.3")])).unwrap();
    let host = inventory.find_host("test").unwrap();
    assert_eq!(host.ssh_target.as_deref(), Some("builder@100.1.2.3"));
    assert_eq!(host.ssh_setting, "${TEST_SSH}");
    let unset = load(&text).unwrap();
    assert_eq!(unset.find_host("test").unwrap().ssh_target, None);
}

#[test]
fn toml_errors_name_the_file_they_came_from() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fleet.toml");
    std::fs::write(&path, "[organization\n").unwrap();
    let parsed = load_err("[organization\n");
    let detail = parsed.strip_prefix("TOML: ").unwrap();
    assert_eq!(
        load_inventory(&path, &env(&[])).unwrap_err().0,
        format!("cannot load {}: {detail}", path.display())
    );
}

#[test]
fn duplicate_runner_name_is_rejected_across_hosts() {
    let text = format!(
        "{}\n[[hosts]]\nid = \"second\"\nplatform = \"linux-x64\"\nssh = \"second\"\nroot = \"~/gh-runners/acme\"\n\
         service_mode = \"systemd\"\nlabels = [\"fleet\", \"linux-build\"]\nrunners = [{{ name = \"test-01\", directory = \"runner-01\" }}]\n",
        base()
    );
    assert_eq!(load_err(&text), "duplicate runner name: test-01");
}

#[test]
fn unknown_platforms_and_service_modes_are_inventory_errors() {
    let e = load_err(&base().replace("platform = \"darwin-arm64\"", "platform = \"darwin-x64\""));
    assert_eq!(e, "test: unsupported platform 'darwin-x64'");
    let e = load_err(&base().replace("service_mode = \"launchagent\"", "service_mode = \"cron\""));
    assert_eq!(e, "test: darwin-arm64 requires service_mode='launchagent'");
}

#[test]
fn linux_host_requires_exactly_one_workload_class() {
    let linux = base()
        .replace("platform = \"darwin-arm64\"", "platform = \"linux-x64\"")
        .replace("service_mode = \"launchagent\"", "service_mode = \"systemd\"")
        .replace("labels = [\"fleet\", \"macos-build\"]", "labels = [\"fleet\"]");
    let expected = "test: include exactly one platform capability label: linux-build, linux-experimental";
    assert_eq!(load_err(&linux), expected);
    let ambiguous = linux.replace(
        "labels = [\"fleet\"]",
        "labels = [\"fleet\", \"linux-build\", \"linux-experimental\"]",
    );
    assert_eq!(load_err(&ambiguous), expected);
}

#[test]
fn more_inventory_rules_match_runner_fleet() {
    let base = base();
    let replaces = |legacy: &str| {
        base.replace(
            "directory = \"runner-01\" }",
            &format!("directory = \"runner-01\", replaces = {{ {legacy} }} }}"),
        )
    };
    let cases = [
        (
            base.replace("https://github.com/acme", "https://github.com/other"),
            "organization url must be 'https://github.com/acme'",
        ),
        (
            base.replace("~/gh-runners/acme", "~/elsewhere"),
            "test: root must be beneath ~/gh-runners",
        ),
        (
            base.replace("~/gh-runners/acme", "~/gh-runners/../x"),
            "test: root may not contain '..'",
        ),
        (
            base.replace("[\"fleet\", \"macos-build\"]", "[\"macos-build\"]"),
            "test: missing required labels: fleet",
        ),
        (
            base.replace("id = \"test\"", "id = \"bad id\""),
            "invalid host id: 'bad id'",
        ),
        (
            base.replace("ssh = \"test-host\"", "ssh = \"test-host\"\nservice_account = \"x\""),
            "test: service_account is supported only on Windows",
        ),
        (
            base.replace("ssh = \"test-host\"", "ssh = \"test-host\"\nenabled = \"no\""),
            "enabled must be true or false",
        ),
        (
            base.replace("[organization]", "[org]"),
            "invalid inventory structure: 'organization'",
        ),
        (
            replaces("name = \"old\", directory = \"/\""),
            "test: legacy path is too broad",
        ),
        (
            replaces("name = \"old\", directory = \"actions\""),
            "test: legacy path must be an exact absolute or ~/ path",
        ),
        (
            replaces("name = \"old\", directory = \"~/a\", repository = \"other/desktop\""),
            "legacy repository must belong to the inventory organization",
        ),
        (
            replaces("name = \"test-01\", directory = \"~/a\""),
            "duplicate runner name: test-01",
        ),
        (
            replaces("name = \"old\", directory = \"~/gh-runners/acme/runner-01\""),
            "duplicate legacy runner path on test: ~/gh-runners/acme/runner-01",
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(load_err(&text), expected);
    }
}

#[test]
fn windows_paths_are_validated_case_insensitively() {
    let windows = inventory_toml(
        r#"
[[hosts]]
id = "win"
platform = "windows-x64"
ssh = "win"
root = "c:/GH-RUNNERS/acme"
service_mode = "windows-service"
labels = ["fleet", "windows-build"]
runners = [
  { name = "w1", directory = "runner-01", replaces = { name = "old", directory = "C:\\actions-runner" } },
  { name = "w2", directory = "RUNNER-01" },
]
"#,
    )
    .replace("https://github.com/acme", "https://github.com/acme/");
    assert_eq!(
        load_err(&windows),
        "duplicate runner path on win: c:\\gh-runners\\acme\\runner-01"
    );
    let outside = windows.replace("c:/GH-RUNNERS/acme", "D:/gh-runners/x");
    assert_eq!(load_err(&outside), "win: Windows root must be beneath C:\\gh-runners");
    let broad = windows
        .replace("C:\\\\actions-runner", "C:\\\\")
        .replace("RUNNER-01", "runner-02");
    assert_eq!(load_err(&broad), "win: legacy Windows path is too broad");
}

#[test]
fn exclude_labels_must_name_a_host_label() {
    let excluding = |label: &str| {
        base().replace(
            "{ name = \"test-01\", directory = \"runner-01\" },",
            &format!("{{ name = \"test-01\", directory = \"runner-01\", exclude_labels = [\"{label}\"] }},"),
        )
    };
    assert_eq!(
        load_err(&excluding("xcode")),
        "test-01: exclude_labels may only remove host labels; 'xcode' is not one"
    );
    assert_eq!(
        load_err(&excluding("fleet")),
        "test-01: the fleet label cannot be excluded"
    );
}

#[test]
fn example_inventory_keeps_the_gui_slots_off_builds() {
    // A GUI test lane shares one desktop, so a runner that takes GUI jobs never
    // also takes builds (builds would occupy the desktop).
    let inventory = example_inventory();
    let mut gui = 0;
    for host in &inventory.hosts {
        for runner in host.desired_runners() {
            let labels = host.labels_for(runner);
            if labels.iter().any(|l| l == "macos-e2e") {
                gui += 1;
                assert!(
                    !labels.iter().any(|l| l == "macos-build"),
                    "{} takes GUI jobs and builds",
                    runner.name
                );
            }
        }
    }
    assert!(gui >= 1, "some runner must take macOS GUI jobs");
    // The Studio still has build capacity.
    let studio = inventory.find_host("studio").unwrap();
    assert!(
        studio
            .desired_runners()
            .any(|r| studio.labels_for(r).iter().any(|l| l == "macos-build"))
    );
}

#[test]
fn explicit_repositories_are_parsed_and_checked() {
    let inventory = load(&format!("repositories = [\"acme/web\", \"Solo/app\"]\n{}", base())).unwrap();
    assert_eq!(inventory.repositories_of("acme"), vec!["web"]);
    assert_eq!(inventory.repositories_of("solo"), vec!["app"]);
    let repositories: Vec<String> = inventory.runner_repositories().into_iter().collect();
    assert_eq!(repositories, vec!["Solo/app", "acme/web"]);
    assert!(load(&base()).unwrap().repositories.is_empty());
    let e = load_err(&format!("repositories = [\"web\"]\n{}", base()));
    assert_eq!(e, "invalid repository: 'web' (use owner/repo)");
    let e = load_err(&format!("repositories = [\"acme/web\", \"ACME/web\"]\n{}", base()));
    assert_eq!(e, "duplicate repository: ACME/web");
}

#[test]
fn host_without_runners_is_valid_for_health_only() {
    let text = inventory_toml(
        r#"
[[hosts]]
id = "ci-linux"
platform = "linux-x64"
ssh = "ci@192.0.2.10"
root = "~/gh-runners"
service_mode = "systemd"
"#,
    );
    let inventory = load(&text).unwrap();
    let host = inventory.find_host("ci-linux").unwrap();
    assert!(host.runners.is_empty());
    assert_eq!(probe_script(host), "set -u");
    // Labels given on a host without runners are still checked.
    let e = load_err(&text.replace(
        "service_mode = \"systemd\"",
        "service_mode = \"systemd\"\nlabels = [\"bad label\"]",
    ));
    assert_eq!(e, "invalid ci-linux label: 'bad label'");
}

#[test]
fn runner_up_section_names_a_posix_coordinator() {
    let with = |section: &str| format!("{section}\n{}", base());
    let inventory = load(&with(
        "[runner_up]\nhost = \"test\"\nconfig = \"~/.config/runner-up/config.json\"",
    ))
    .unwrap();
    let runner_up = inventory.runner_up.unwrap();
    assert_eq!((runner_up.program.as_str(), runner_up.pools.len()), ("runner-up", 0));
    for (section, message) in [
        (
            "[runner_up]\nhost = \"nope\"\nconfig = \"/etc/ru.json\"",
            "runner_up host is not an inventory host: 'nope'",
        ),
        (
            "[runner_up]\nhost = \"test\"\nconfig = \"ru.json\"",
            "runner_up config must be an absolute or ~/ path",
        ),
        ("[runner_up]\nhost = \"test\"", "invalid inventory structure: 'config'"),
        (
            "[runner_up]\nhost = \"test\"\nconfig = \"/etc/ru.json\"\npools = [\"bad pool\"]",
            "invalid runner_up pool: 'bad pool'",
        ),
    ] {
        assert_eq!(load_err(&with(section)), message);
    }
}

#[test]
fn rollout_entries_are_parsed_and_checked() {
    let with = |entry: &str| format!("{}\n[[rollout]]\n{entry}", base());
    let inventory = load(&with(
        "repo = \"acme/web\"\nstate = \"pr-open\"\nold_runners = [\"old-1\"]",
    ))
    .unwrap();
    let entry = &inventory.rollout[0];
    assert_eq!(
        (entry.repo.as_str(), entry.state),
        ("acme/web", super::super::model::RolloutState::PrOpen)
    );
    assert_eq!((entry.old_runners.len(), entry.safe_to_retire), (1, false));
    for (entry, message) in [
        (
            "repo = \"acme/web\"\nstate = \"done\"",
            "acme/web: state must be registered, pr-open, green or merged",
        ),
        (
            "repo = \"web\"\nstate = \"green\"",
            "invalid rollout repo: 'web' (use owner/repo)",
        ),
        (
            "repo = \"acme/web\"\nstate = \"green\"\nold_runners = [\"a b\"]",
            "invalid acme/web old runner: 'a b'",
        ),
        (
            "repo = \"acme/web\"\nstate = \"green\"\nsafe_to_retire = \"yes\"",
            "safe_to_retire must be true or false",
        ),
    ] {
        assert_eq!(load_err(&with(entry)), message);
    }
}

#[test]
fn macos_lane_layout_puts_each_runner_in_its_lane() {
    let lanes = |root: &str, platform: &str, mode: &str, directory: &str| {
        let label = if platform == "linux-x64" {
            "linux-build"
        } else {
            "macos-build"
        };
        inventory_toml(&format!(
            r#"
[[hosts]]
id = "m4"
platform = "{platform}"
ssh = "m4"
root = "{root}"
service_mode = "{mode}"
labels = ["fleet", "{label}"]
runners = [{{ name = "m4-ios", directory = "{directory}" }}]
"#
        ))
    };
    let mac = |root: &str, directory: &str| lanes(root, "darwin-arm64", "launchagent", directory);
    for root in ["/Users/builder/actions-runners", "~/actions-runners"] {
        let inventory = load(&mac(root, "ios/actions-runner")).unwrap();
        let host = inventory.find_host("m4").unwrap();
        assert_eq!(host.runner_path(&host.runners[0]), format!("{root}/ios/actions-runner"));
    }
    assert_eq!(
        load_err(&mac("/Users/builder/actions-runners", "ios")),
        "m4: runner directory must be <lane>/actions-runner under /Users/builder/actions-runners: 'ios'"
    );
    assert!(load_err(&mac("/Users/builder/actions-runners", "../actions-runner")).contains("<lane>/actions-runner"));
    assert!(load_err(&mac("/Users/builder/actions-runners", "ios/other")).contains("<lane>/actions-runner"));
    for root in [
        "/Users/builder/actions-runners/ios",
        "/Users/../actions-runners",
        "/home/builder/actions-runners",
    ] {
        assert_eq!(
            load_err(&mac(root, "ios/actions-runner")),
            "m4: root must be beneath ~/gh-runners"
        );
    }
    assert_eq!(
        load_err(&lanes(
            "~/actions-runners",
            "linux-x64",
            "systemd",
            "ios/actions-runner"
        )),
        "m4: root must be beneath ~/gh-runners",
        "the lane layout is macOS only"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// `slopalytics` parses only as one of the API's machine names, and each name links one host.
    #[test]
    fn slopalytics_names_one_api_machine_per_host(
        value in prop_oneof![
            proptest::sample::select(crate::recording::SlopalyticsMachine::ALL.to_vec()).prop_map(|m| m.as_str().to_string()),
            "[a-zA-Z0-9-]{0,14}",
        ],
        twice in any::<bool>(),
    ) {
        let linked = |id: &str| format!(
            "\n[[hosts]]\nid = \"{id}\"\nplatform = \"linux-x64\"\nssh = \"{id}\"\nroot = \"~/gh-runners/acme\"\n\
             service_mode = \"systemd\"\nslopalytics = \"{value}\"\n"
        );
        let text = format!("{}{}{}", base(), linked("one"), if twice { linked("two") } else { String::new() });
        match (crate::recording::SlopalyticsMachine::parse(&value), load(&text)) {
            (Some(machine), Ok(inventory)) => {
                prop_assert!(!twice);
                prop_assert_eq!(inventory.find_host("one").unwrap().slopalytics, Some(machine));
                prop_assert_eq!(inventory.find_host("test").unwrap().slopalytics, None);
            }
            (Some(_), Err(e)) => {
                prop_assert!(twice);
                prop_assert_eq!(e.0, format!("two: slopalytics '{value}' names another host too"));
            }
            (None, Ok(_)) => prop_assert!(false, "{value:?} is not an API machine"),
            (None, Err(e)) => prop_assert!(e.0.starts_with("one: slopalytics must be one of 'macmini', "), "{}", e.0),
        }
    }

    /// `t3_environment` is an optional non-blank ID, read back trimmed, and each ID names one host.
    #[test]
    fn t3_environment_names_one_host_per_id(value in "[ a-z0-9-]{0,12}", twice in any::<bool>()) {
        let linked = |id: &str| format!(
            "\n[[hosts]]\nid = \"{id}\"\nplatform = \"linux-x64\"\nssh = \"{id}\"\nroot = \"~/gh-runners/acme\"\n\
             service_mode = \"systemd\"\nt3_environment = \"{value}\"\n"
        );
        let text = format!("{}{}{}", base(), linked("one"), if twice { linked("two") } else { String::new() });
        let trimmed = value.trim();
        match load(&text) {
            Ok(inventory) => {
                prop_assert!(!trimmed.is_empty() && !twice);
                prop_assert_eq!(inventory.find_host("one").unwrap().t3_environment.as_deref(), Some(trimmed));
                prop_assert_eq!(inventory.find_host("test").unwrap().t3_environment.as_deref(), None);
            }
            Err(e) if trimmed.is_empty() => prop_assert_eq!(e.0, "one: t3_environment must be a non-empty string"),
            Err(e) => {
                prop_assert!(twice);
                prop_assert_eq!(e.0, format!("two: t3_environment '{trimmed}' names another host too"));
            }
        }
    }

    /// `kind` is optional and defaults to a machine. A string parses only as one of the five
    /// kinds, and each kind written out reads back as itself.
    #[test]
    fn host_kind_defaults_to_machine_and_parses_only_known_kinds(
        value in proptest::option::of(prop_oneof![
            proptest::sample::select(HostKind::ALL.to_vec()).prop_map(|k| k.as_str().to_string()),
            "[a-zA-Z0-9-]{0,10}",
        ]),
    ) {
        let line = value.as_ref().map(|v| format!("kind = \"{v}\"\n")).unwrap_or_default();
        let text = format!(
            "{}\n[[hosts]]\nid = \"one\"\nplatform = \"linux-x64\"\nssh = \"one\"\nroot = \"~/gh-runners/acme\"\n\
             service_mode = \"systemd\"\n{line}",
            base()
        );
        match (value.as_deref().map(HostKind::parse), load(&text)) {
            (None, Ok(inventory)) => prop_assert_eq!(inventory.find_host("one").unwrap().kind, HostKind::Machine),
            (Some(Some(kind)), Ok(inventory)) => {
                prop_assert_eq!(inventory.find_host("one").unwrap().kind, kind);
                prop_assert_eq!(kind.to_string(), value.unwrap());
            }
            (Some(None), Err(e)) => prop_assert_eq!(
                e.0,
                format!("one: kind must be machine, node, vps, storage or runner, not '{}'", value.unwrap())
            ),
            (parsed, result) => prop_assert!(false, "{value:?} parsed as {parsed:?} but loaded as {result:?}"),
        }
        prop_assert_eq!(load(&base()).unwrap().find_host("test").unwrap().kind, HostKind::Machine);
    }
}

#[test]
fn host_kind_must_be_a_string() {
    let text = format!(
        "{}\n[[hosts]]\nid = \"one\"\nplatform = \"linux-x64\"\nssh = \"one\"\nroot = \"~/gh-runners/acme\"\n\
         service_mode = \"systemd\"\nkind = 3\n",
        base()
    );
    assert_eq!(load(&text).unwrap_err().0, "one: kind must be a string");
}

#[test]
fn slopalytics_url_must_be_an_http_url() {
    let parsed = |value: &str| load(&format!("slopalytics_url = \"{value}\"\n{}", base())).map(|i| i.slopalytics_url);
    assert_eq!(
        parsed("https://slopalytics.example.ts.net:8449"),
        Ok(Some("https://slopalytics.example.ts.net:8449".into()))
    );
    for bad in ["slopalytics.example.ts.net", "ftp://example.com", "http://"] {
        assert_eq!(
            parsed(bad).unwrap_err().0,
            format!("slopalytics_url must be an http or https URL, not '{bad}'")
        );
    }
    assert_eq!(load(&base()).unwrap().slopalytics_url, None);
}

#[test]
fn a_system_service_runner_is_an_absolute_lane_of_a_mac_and_declares_no_change() {
    let inventory = watched_inventory();
    let host = inventory.find_host("test").unwrap();
    assert_eq!(
        host.runner_path(&host.runners[1]),
        "/Users/ci/actions-runners/cad/actions-runner"
    );

    let runner = |fields: &str| base().replace("directory = \"runner-01\"", fields);
    let lane = "directory = \"/Users/ci/actions-runners/cad/actions-runner\"";
    for (fields, expected) in [
        (lane.to_string(), "must be one safe path component"),
        (
            "directory = \"runner-01\", system_service = \"com.example.cad\"".into(),
            "must be /Users/<user>/actions-runners/<lane>/actions-runner",
        ),
        (
            "directory = \"/Users/../actions-runners/cad/actions-runner\", system_service = \"com.example.cad\"".into(),
            "must be /Users/<user>/actions-runners/<lane>/actions-runner",
        ),
        (
            format!("{lane}, system_service = \"x; reboot\""),
            "invalid test-01 system_service",
        ),
        (format!("{lane}, system_service = 1"), "system_service"),
        (
            format!("{lane}, system_service = \"com.example.cad\", decommission = true"),
            "only watched",
        ),
        (
            format!(
                "{lane}, system_service = \"com.example.cad\", replaces = {{ name = \"old\", directory = \"~/old\" }}"
            ),
            "only watched",
        ),
    ] {
        let error = load_err(&runner(&fields));
        assert!(error.contains(expected), "{fields}: {error}");
    }
    let twice = base().replace(
        "directory = \"runner-01\" },",
        "directory = \"/Users/ci/actions-runners/a/actions-runner\", system_service = \"com.example.cad\" },\n  \
         { name = \"b\", directory = \"/Users/ci/actions-runners/b/actions-runner\", system_service = \"com.example.cad\" },",
    );
    assert_eq!(load_err(&twice), "duplicate system_service on test: com.example.cad");
    let cased = base().replace(
        "directory = \"runner-01\" },",
        &format!(
            "directory = \"runner-01\" }},\n  {{ name = \"TEST-01\", {lane}, system_service = \"com.example.cad\" }},"
        ),
    );
    assert_eq!(load_err(&cased), "duplicate runner name: TEST-01 (names ignore case)");
    let linux = runner(&format!("{lane}, system_service = \"com.example.cad\""))
        .replace("darwin-arm64", "linux-x64")
        .replace("launchagent", "systemd")
        .replace("macos-build", "linux-build");
    assert_eq!(load_err(&linux), "test-01: system_service is supported only on macOS");
}
