//! The committed example configuration parses, and the timing rules refuse bad values.

use std::path::Path;

use fleet_sched::config::{LEGACY_CLIENT_NAME, ServiceConfig};
use fleet_sched::core::auth::{Grant, Role};
use fleet_sched::core::{MachineId, PlacementMode, TrustClass};

#[test]
fn the_example_configuration_and_classes_parse() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fleet-sched.example.toml");
    let config = ServiceConfig::load(&path).unwrap();
    assert_eq!(config.core.machines.len(), 3);
    assert_eq!(
        config.core.machines[&MachineId::from("mac-build-01")].trust,
        TrustClass::Trusted
    );
    assert_eq!(
        config.core.machines[&MachineId::from("linux-vm-01")].trust,
        TrustClass::Disposable
    );
    assert_eq!(
        config.core.machines[&MachineId::from("mac-build-01")].placement,
        PlacementMode::Automatic
    );
    assert_eq!(config.classes.len(), 13);
    assert_eq!(config.core.hosts.len(), 1);
    assert!(config.credentials.iter().any(|c| c.caller.role() == Role::Client));
    assert!(config.credentials.iter().any(|c| c.caller.role() == Role::Worker));
    assert!(config.credentials.iter().any(|c| c.caller.role() == Role::Operator));
}

#[test]
fn credentials_reject_illegal_role_and_machine_combinations() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("classes.toml"),
        folder.path().join("classes.toml"),
    )
    .unwrap();
    let base = r#"
listen = "127.0.0.1:7480"
data = "data"
classes = "classes.toml"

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

[[machines]]
id = "mac-build-01"
os = "macos"
arch = "arm64"
trust = "trusted"
cores = 8
load_knee = 1.5
swap_limit_mib = 1024
work_volume = "/"
speed = 1.0
link_mib_per_s = 100
"#;

    let load = |name: &str, top_extra: &str, bottom_extra: &str| {
        let file = folder.path().join(name);
        std::fs::write(&file, format!("{top_extra}\n{base}\n{bottom_extra}")).unwrap();
        ServiceConfig::load(&file)
    };

    // Legacy single token_file parses as one client-only credential.
    let legacy = load("legacy.toml", r#"token_file = "shared.token""#, "").unwrap();
    assert_eq!(legacy.credentials.len(), 1);
    assert_eq!(legacy.credentials[0].caller.name.0, LEGACY_CLIENT_NAME);
    assert_eq!(legacy.credentials[0].caller.grant, Grant::Client);

    // Valid role-scoped credentials without legacy token_file parse cleanly.
    let scoped = load(
        "scoped.toml",
        "",
        r#"
[[credentials]]
name = "agent"
role = "client"
token_file = "client.token"

[[credentials]]
name = "worker-mac"
role = "worker"
machine = "mac-build-01"
token_file = "worker.token"

[[credentials]]
name = "ops-alice"
role = "operator"
token_file = "operator.token"
"#,
    )
    .unwrap();
    assert_eq!(scoped.credentials.len(), 3);
    assert_eq!(
        scoped.credentials[1].caller.grant,
        Grant::Worker {
            machine: MachineId::from("mac-build-01"),
        }
    );

    // Illegal states must not parse.
    for (case, snippet) in [
        ("no credentials at all", ""),
        (
            "worker without machine",
            r#"
[[credentials]]
name = "worker-missing-machine"
role = "worker"
token_file = "w.token"
"#,
        ),
        (
            "client with machine",
            r#"
[[credentials]]
name = "client-with-machine"
role = "client"
machine = "mac-build-01"
token_file = "c.token"
"#,
        ),
        (
            "operator with machine",
            r#"
[[credentials]]
name = "operator-with-machine"
role = "operator"
machine = "mac-build-01"
token_file = "o.token"
"#,
        ),
        (
            "unknown role",
            r#"
[[credentials]]
name = "root"
role = "admin"
token_file = "r.token"
"#,
        ),
        (
            "worker for unknown machine",
            r#"
[[credentials]]
name = "worker-ghost"
role = "worker"
machine = "ghost-01"
token_file = "g.token"
"#,
        ),
        (
            "duplicate credential names",
            r#"
[[credentials]]
name = "same"
role = "client"
token_file = "a.token"

[[credentials]]
name = "same"
role = "operator"
token_file = "b.token"
"#,
        ),
    ] {
        let err = load(&format!("{}.toml", case.replace(' ', "_")), "", snippet).unwrap_err();
        assert!(!err.to_string().is_empty(), "{case} unexpectedly parsed");
    }
}

#[test]
fn a_stale_limit_as_long_as_the_lease_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let example =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("fleet-sched.example.toml")).unwrap();
    let broken = example.replace("stale_after_ms = 15000", "stale_after_ms = 30000");
    std::fs::write(folder.path().join("service.toml"), broken).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("classes.toml"),
        folder.path().join("classes.toml"),
    )
    .unwrap();
    let error = ServiceConfig::load(&folder.path().join("service.toml"))
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with("The stale limit (30000 ms) must be shorter than the lease period (30000 ms)."),
        "{error}"
    );
}

#[test]
fn thread_provider_limits_parse_and_refuse_invalid_provider_names() {
    let folder = tempfile::tempdir().unwrap();
    let example =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("fleet-sched.example.toml")).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("classes.toml"),
        folder.path().join("classes.toml"),
    )
    .unwrap();

    let valid = format!(
        "{example}\n[threads]\ncores_per_thread = 1\nmb_per_thread = 1000\n[threads.providers]\nprovider-a = 4\n[threads.hosts.rack]\nlimit = 4\n[threads.hosts.rack.environments.east]\nlimit = 4\nprotect_cores = 1\nprotect_mb = 1000\nprojects = [\"example/repo\"]\n"
    );
    std::fs::write(folder.path().join("valid.toml"), valid).unwrap();
    let config = ServiceConfig::load(&folder.path().join("valid.toml")).unwrap();
    let threads = config.threads.expect("threads configured");
    assert_eq!(threads.providers.get("provider-a"), Some(&4));

    for bad in ["\"\"", "\" provider-a\"", "\"provider-a/model\""] {
        let broken = format!(
            "{example}\n[threads]\ncores_per_thread = 1\nmb_per_thread = 1000\n[threads.providers]\n{bad} = 2\n[threads.hosts.rack]\nlimit = 4\n[threads.hosts.rack.environments.east]\nlimit = 4\nprotect_cores = 1\nprotect_mb = 1000\nprojects = [\"example/repo\"]\n"
        );
        std::fs::write(folder.path().join("bad.toml"), broken).unwrap();
        let error = ServiceConfig::load(&folder.path().join("bad.toml"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("provider names"), "{bad}: {error}");
    }
}

#[test]
fn machines_require_trust_and_default_placement_to_automatic() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("classes.toml"),
        folder.path().join("classes.toml"),
    )
    .unwrap();
    let header = r#"
listen = "127.0.0.1:7480"
data = "data"
token_file = "shared.token"
classes = "classes.toml"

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
    let load = |name: &str, machines: &str| {
        let file = folder.path().join(name);
        std::fs::write(&file, format!("{header}\n{machines}")).unwrap();
        ServiceConfig::load(&file)
    };

    // Missing trust is rejected with a clear error naming the machine and valid values.
    let err = load(
        "missing-trust.toml",
        r#"
[[machines]]
id = "no-trust-01"
os = "linux"
arch = "x86-64"
cores = 4
load_knee = 1.5
swap_limit_mib = 512
work_volume = "/"
speed = 1.0
link_mib_per_s = 100
"#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("no-trust-01") && err.contains("trusted") && err.contains("disposable"),
        "{err}"
    );

    // Unknown trust value is rejected.
    let err = load(
        "bad-trust.toml",
        r#"
[[machines]]
id = "bad-trust-01"
os = "linux"
arch = "x86-64"
trust = "untrusted"
cores = 4
load_knee = 1.5
swap_limit_mib = 512
work_volume = "/"
speed = 1.0
link_mib_per_s = 100
"#,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("trusted") && err.contains("disposable"), "{err}");

    // Valid trusted/disposable machines parse; placement defaults to automatic and accepts manual.
    let cfg = load(
        "valid-trust-placement.toml",
        r#"
[[machines]]
id = "auto-trusted"
os = "linux"
arch = "x86-64"
trust = "trusted"
cores = 4
load_knee = 1.5
swap_limit_mib = 512
work_volume = "/"
speed = 1.0
link_mib_per_s = 100

[[machines]]
id = "manual-disposable"
os = "linux"
arch = "x86-64"
trust = "disposable"
placement = "manual"
cores = 4
load_knee = 1.5
swap_limit_mib = 512
work_volume = "/"
speed = 1.0
link_mib_per_s = 100
"#,
    )
    .unwrap();
    assert_eq!(
        cfg.core.machines[&MachineId::from("auto-trusted")].trust,
        TrustClass::Trusted
    );
    assert_eq!(
        cfg.core.machines[&MachineId::from("auto-trusted")].placement,
        PlacementMode::Automatic
    );
    assert_eq!(
        cfg.core.machines[&MachineId::from("manual-disposable")].trust,
        TrustClass::Disposable
    );
    assert_eq!(
        cfg.core.machines[&MachineId::from("manual-disposable")].placement,
        PlacementMode::Manual
    );
}

#[test]
fn thread_hold_ttl_uses_default_and_validates_bounds() {
    let folder = tempfile::tempdir().unwrap();
    let example =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("fleet-sched.example.toml")).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("classes.toml"),
        folder.path().join("classes.toml"),
    )
    .unwrap();

    let suffix = "[threads.hosts.rack]\nlimit = 4\n[threads.hosts.rack.environments.east]\nlimit = 4\nprotect_cores = 1\nprotect_mb = 1000\nprojects = [\"example/repo\"]\n";

    // Default hold_ttl_ms applies when omitted.
    let default_cfg = format!("{example}\n[threads]\ncores_per_thread = 1\nmb_per_thread = 1000\n{suffix}");
    std::fs::write(folder.path().join("default.toml"), default_cfg).unwrap();
    let loaded = ServiceConfig::load(&folder.path().join("default.toml")).unwrap();
    assert_eq!(
        loaded.threads.expect("threads").hold_ttl_ms.get(),
        fleet_sched::core::threads::DEFAULT_HOLD_TTL_MS
    );

    // Custom valid hold_ttl_ms parses cleanly.
    let custom_cfg =
        format!("{example}\n[threads]\ncores_per_thread = 1\nmb_per_thread = 1000\nhold_ttl_ms = 60000\n{suffix}");
    std::fs::write(folder.path().join("custom.toml"), custom_cfg).unwrap();
    let loaded = ServiceConfig::load(&folder.path().join("custom.toml")).unwrap();
    assert_eq!(loaded.threads.expect("threads").hold_ttl_ms.get(), 60_000);

    // Zero hold_ttl_ms is refused.
    let zero_cfg =
        format!("{example}\n[threads]\ncores_per_thread = 1\nmb_per_thread = 1000\nhold_ttl_ms = 0\n{suffix}");
    std::fs::write(folder.path().join("zero.toml"), zero_cfg).unwrap();
    assert!(ServiceConfig::load(&folder.path().join("zero.toml")).is_err());

    // Excessively large hold_ttl_ms is refused with a clear operator message.
    let huge = fleet_sched::core::threads::MAX_HOLD_TTL_MS + 1;
    let huge_cfg =
        format!("{example}\n[threads]\ncores_per_thread = 1\nmb_per_thread = 1000\nhold_ttl_ms = {huge}\n{suffix}");
    std::fs::write(folder.path().join("huge.toml"), huge_cfg).unwrap();
    let err = ServiceConfig::load(&folder.path().join("huge.toml"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("hold_ttl_ms"), "{err}");

    // Default max_clock_skew_ms applies when omitted.
    let loaded = ServiceConfig::load(&folder.path().join("default.toml")).unwrap();
    assert_eq!(
        loaded.threads.expect("threads").max_clock_skew_ms.get(),
        fleet_sched::core::threads::DEFAULT_MAX_CLOCK_SKEW_MS
    );

    // Custom valid max_clock_skew_ms parses cleanly.
    let skew_cfg =
        format!("{example}\n[threads]\ncores_per_thread = 1\nmb_per_thread = 1000\nmax_clock_skew_ms = 5000\n{suffix}");
    std::fs::write(folder.path().join("skew.toml"), skew_cfg).unwrap();
    let loaded = ServiceConfig::load(&folder.path().join("skew.toml")).unwrap();
    assert_eq!(loaded.threads.expect("threads").max_clock_skew_ms.get(), 5_000);

    // Zero max_clock_skew_ms is refused.
    let zero_skew =
        format!("{example}\n[threads]\ncores_per_thread = 1\nmb_per_thread = 1000\nmax_clock_skew_ms = 0\n{suffix}");
    std::fs::write(folder.path().join("zero_skew.toml"), zero_skew).unwrap();
    assert!(ServiceConfig::load(&folder.path().join("zero_skew.toml")).is_err());

    // Excessively large max_clock_skew_ms is refused with a clear operator message.
    let huge_skew = fleet_sched::core::threads::MAX_MAX_CLOCK_SKEW_MS + 1;
    let huge_skew_cfg = format!(
        "{example}\n[threads]\ncores_per_thread = 1\nmb_per_thread = 1000\nmax_clock_skew_ms = {huge_skew}\n{suffix}"
    );
    std::fs::write(folder.path().join("huge_skew.toml"), huge_skew_cfg).unwrap();
    let err = ServiceConfig::load(&folder.path().join("huge_skew.toml"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("max_clock_skew_ms"), "{err}");
}
