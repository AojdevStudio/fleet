//! Prints the demo `FleetView` as JSON at a fixed time. Used as the frontend
//! test fixture and the browser-preview dataset:
//!
//!     cargo run -q -p fleet --example demo_json > src/fixtures/demo-fleet.json
//!     cargo run -q -p fleet --example demo_json projects > src/fixtures/demo-projects.json
//!     cargo run -q -p fleet --example demo_json checks > src/fixtures/demo-checks.json

fn main() {
    let json = match std::env::args().nth(1).as_deref() {
        Some("projects") => fleet::demo_projects::fixture_json(),
        Some("checks") => fleet::demo_checks::fixture_json(),
        _ => fleet::demo::fixture_json(),
    };
    print!("{json}");
}
