//! The committed example configuration parses, and the timing rules refuse bad values.

use std::path::Path;

use fleet_sched::config::ServiceConfig;

#[test]
fn the_example_configuration_and_classes_parse() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fleet-sched.example.toml");
    let config = ServiceConfig::load(&path).unwrap();
    assert_eq!(config.core.machines.len(), 3);
    assert_eq!(config.classes.len(), 13);
    assert_eq!(config.core.hosts.len(), 1);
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
