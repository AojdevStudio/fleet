//! Prints the demo `FleetView` as JSON at a fixed time. Used as the frontend
//! test fixture and the browser-preview dataset:
//!
//!     cargo run -q -p fleet --example demo_json > src/fixtures/demo-fleet.json

fn main() {
    print!("{}", fleet::demo::fixture_json());
}
