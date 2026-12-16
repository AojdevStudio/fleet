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
