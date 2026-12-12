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
