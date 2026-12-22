//! Fictional approved projects for demo data. The rows come from the real rules over made-up facts,
//! so the demo can't show a state the app would not.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde_json::json;

use crate::broker::view::FleetBoard;
use crate::projects::{Approved, Facts, ProjectsView, assess_all};

const APPROVED: &str = r#"
[[machines]]
id = "studio"
ssh = "studio"
t3_environment = "env-studio"

[[machines]]
id = "mac-mini-02"
ssh = "mini"
t3_environment = "env-mini-02"

[[machines]]
id = "dev-box"
ssh = "dev-box"
t3_environment = "env-dev-box"

[[projects]]
repository = "github.com/acme/api"
models = ["codex/gpt-example", "claudeAgent/claude-example"]
checkouts = { studio = "~/projects/api", mac-mini-02 = "~/projects/api", dev-box = "~/api" }

[[projects]]
repository = "github.com/acme/web"
models = ["codex/gpt-example"]
checkouts = { studio = "~/projects/web", dev-box = "~/web" }
"#;

fn facts(environment: &str, places: bool, checkouts: &[(&str, &str, bool, u32)]) -> Facts {
    let commit = "4f0c2b7d9e1a3c5b7d9f1e3a5c7b9d1f3e5a7c9b";
    let url = |name: &str| format!("https://github.com/acme/{name}.git");
    let listed: Vec<_> = checkouts
        .iter()
        .filter(|(_, state, _, _)| *state == "repository")
        .map(|(name, ..)| json!({"root": format!("/work/{name}"), "unread": false, "archived": false, "canonical": url(name), "origin": url(name)}))
        .collect();
    let seen: BTreeMap<_, _> = checkouts
        .iter()
        .map(|(name, state, has_commit, dirty)| {
            let remote = (*state == "repository").then(|| url(name));
            let checkout = json!({
                "path": format!("/work/{name}"), "state": state, "canonical": remote, "origin": remote, "dirty": dirty,
                "commit": commit, "has_commit": has_commit, "free_mb": 240_000, "error": null,
            });
            (format!("github.com/acme/{name}"), checkout)
        })
        .collect();
    serde_json::from_value(json!({
        "environment": environment, "server": {"version": "1.4.0", "places": places},
        "providers": {"codex": ["gpt-example"]}, "providers_unread": [], "projects": listed, "error": null, "checkouts": seen,
    }))
    .expect("the demo facts are valid")
}

fn board() -> FleetBoard {
    let environment =
        |projects: &[&str]| json!({"limit": 2, "protectCores": 2, "protectMb": 8000, "projects": projects});
    let host = |id: &str, projects: &[&str]| json!({"limit": 2, "environments": {id: environment(projects)}});
    let both = ["github.com/acme/api", "github.com/acme/web"];
    serde_json::from_value(json!({
        "nowMs": 0, "clockSkewMs": 0, "holds": {}, "providers": [], "requests": [],
        "policy": {
            "coresPerThread": 1, "mbPerThread": 1500, "holdTtlMs": 14_400_000, "maxClockSkewMs": 60_000, "providers": {},
            "hosts": {
                "studio": host("env-studio", &both), "mini": host("env-mini-02", &both), "dev": host("env-dev-box", &both[..1]),
            },
        },
        "totals": {"requests": 0, "waiting": 0, "held": 0, "expired": 0, "finished": 0, "withdrawn": 0, "ranLocally": 0, "futureDated": 0},
    }))
    .expect("the demo board is valid")
}

pub fn view(now: DateTime<Utc>) -> ProjectsView {
    let approved = Approved::parse(APPROVED).expect("the demo file is valid");
    let read = BTreeMap::from([
        (
            "studio".to_string(),
            Ok(facts(
                "env-studio",
                true,
                &[("api", "repository", true, 3), ("web", "repository", false, 0)],
            )),
        ),
        (
            "mac-mini-02".to_string(),
            Err("no answer within 20 seconds".to_string()),
        ),
        (
            "dev-box".to_string(),
            Ok(facts(
                "env-dev-box",
                true,
                &[("api", "absent", false, 0), ("web", "repository", true, 0)],
            )),
        ),
    ]);
    ProjectsView::Read {
        path: "/Users/you/fleet/inventory/projects.toml".into(),
        read_at: now,
        rows: assess_all(&approved, &read, Ok(&board())),
    }
}

/// The browser preview's dataset, at the demo fixture's fixed time.
pub fn fixture_json() -> String {
    let now = DateTime::from_timestamp(1_791_028_800, 0).expect("a valid fixed time");
    serde_json::to_string_pretty(&view(now)).expect("json") + "\n"
}
