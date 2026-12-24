//! The checked-in demo fixture matches what the Rust view produces now.

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/fixtures/demo-fleet.json");

#[test]
fn checked_in_demo_fixture_matches_the_demo_view() {
    let checked_in = std::fs::read_to_string(FIXTURE).unwrap_or_default();
    assert!(
        checked_in == fleet::demo::fixture_json(),
        "src/fixtures/demo-fleet.json is out of date with the demo view. Regenerate it and commit the result:\n  \
         cargo run -q -p fleet --example demo_json > src/fixtures/demo-fleet.json"
    );
}

#[test]
fn checked_in_demo_projects_match_the_demo_view() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/fixtures/demo-projects.json");
    assert!(
        std::fs::read_to_string(path).unwrap_or_default() == fleet::demo_projects::fixture_json(),
        "src/fixtures/demo-projects.json is out of date. Regenerate it and commit the result:\n  \
         cargo run -q -p fleet --example demo_json projects > src/fixtures/demo-projects.json"
    );
}

#[test]
fn checked_in_demo_checks_match_the_demo_view() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/fixtures/demo-checks.json");
    assert!(
        std::fs::read_to_string(path).unwrap_or_default() == fleet::demo_checks::fixture_json(),
        "src/fixtures/demo-checks.json is out of date. Regenerate it and commit the result:\n  \
         cargo run -q -p fleet --example demo_json checks > src/fixtures/demo-checks.json"
    );
}
