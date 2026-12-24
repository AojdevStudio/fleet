//! A fictional health and drift answer for demo data. It goes through the real parser, so the demo
//! can't show a state the app would not. Each state the app can show appears at least once.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::json;

use crate::read_checks::{ChecksView, parse};

fn answer(now: DateTime<Utc>) -> String {
    let ago = |minutes: i64| (now - Duration::minutes(minutes)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let row = |state: &str, detail: &str| json!({"state": state, "detail": detail, "at": ago(6), "unread": 0, "only_unread": false});
    let unread = json!({"state": "unknown", "detail": "unknown github ssh push not read: this run may not use ssh", "at": ago(6), "unread": 1, "only_unread": true});
    let refused =
        json!({"state": "denied", "detail": "T3 refused: this project does not allow the check", "asked": ago(7)});
    let silent = json!({"state": "unavailable", "detail": "no reply within 9 minutes", "asked": ago(7)});
    let old = |state: &str| json!({"state": state, "detail": "", "at": ago(180), "unread": 0, "only_unread": false});
    json!({
        "schema": "fleet-read-answer/v1",
        "at": ago(5),
        "machines": {
            "studio": {"health": row("healthy", ""), "config": row("match", "")},
            "mac-mini-02": {"health": row("fault", "disk / is 93% full"), "config": unread},
            "dev-laptop": {"health": row("healthy", ""), "config": row("drift", "drift shell-settings: 2 files differ from main")},
            "pve-01": {"health": row("unknown", "journal missing: this account cannot read the system journal"), "config": unread},
            "dev-box": {"health": old("healthy"), "config": old("match")},
            "mac-mini-03": {"health": refused, "config": refused},
            "win-builder": {"health": silent, "config": silent},
            "spare-laptop": {"health": row("healthy", ""), "config": unread},
        },
    })
    .to_string()
}

pub fn view(now: DateTime<Utc>) -> ChecksView {
    let (at, machines) = parse(&answer(now)).expect("the demo answer is valid");
    ChecksView::Read {
        path: "/Users/you/fleet/inventory/fleet-read.json".into(),
        at,
        machines,
    }
}

/// The browser preview's dataset, at the demo fixture's fixed time.
pub fn fixture_json() -> String {
    let now = DateTime::from_timestamp(1_791_028_800, 0).expect("a valid fixed time");
    serde_json::to_string_pretty(&view(now)).expect("json") + "\n"
}
