use std::collections::BTreeSet;

use proptest::prelude::*;

use super::super::model::{FleetPlanAction, PlanItem, is_active};
use super::super::parity;
use super::super::plan::generate_plan;
use super::super::state::{build_status_rows, label_drift};
use super::*;

const ALL_PLAN_ACTIONS: [FleetPlanAction; 17] = [
    FleetPlanAction::Install,
    FleetPlanAction::ReconcileLabels,
    FleetPlanAction::AssignGroup,
    FleetPlanAction::StartService,
    FleetPlanAction::RetireLegacy,
    FleetPlanAction::Decommission,
    FleetPlanAction::NoChange,
    FleetPlanAction::Restart,
    FleetPlanAction::Inspect,
    FleetPlanAction::InspectOffline,
    FleetPlanAction::InspectGroup,
    FleetPlanAction::PreserveLegacy,
    FleetPlanAction::PreserveService,
    FleetPlanAction::PreserveDecommission,
    FleetPlanAction::RepairRegistration,
    FleetPlanAction::RecoverLocal,
    FleetPlanAction::HardenGroup,
];

fn arb_plan_action() -> impl Strategy<Value = FleetPlanAction> {
    prop::sample::select(ALL_PLAN_ACTIONS.to_vec())
}

fn arb_github_runner(name: String) -> impl Strategy<Value = GithubRunner> {
    let status = prop_oneof![Just("online"), Just("offline")];
    let labels = prop::collection::btree_set(
        prop::sample::select(vec![
            "self-hosted",
            "macOS",
            "ARM64",
            "fleet",
            "macos-build",
            "xcode",
            "extra",
        ]),
        0..6,
    );
    let custom = prop::collection::btree_set(
        prop::sample::select(vec!["fleet", "macos-build", "xcode", "extra", "rogue"]),
        0..4,
    );
    (status, any::<bool>(), labels, custom, prop::option::of(any::<bool>())).prop_map(
        move |(status, busy, labels, custom, in_desired_group)| {
            let mut runner = GithubRunner::new(
                11,
                &name,
                status,
                busy,
                &labels.into_iter().collect::<Vec<_>>(),
                in_desired_group,
            );
            runner.custom_labels = custom.into_iter().map(str::to_string).collect();
            runner
        },
    )
}

fn arb_local_runner(name: String, path: String) -> impl Strategy<Value = LocalRunner> {
    let service = prop_oneof![Just("active"), Just("running"), Just("stopped"), Just("missing")];
    (any::<bool>(), service, prop::option::of(Just("2.337.0")))
        .prop_map(move |(configured, service, version)| LocalRunner::new(&name, &path, configured, service, version))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn plan_item_serde_always_reclassifies_apply_and_preserves_parity(
        action in arb_plan_action(),
        host in "[a-z0-9-]{1,12}",
        runner in "[a-z0-9-]{1,12}",
        reason in "[a-zA-Z0-9 ;:_./-]{1,32}",
        command in prop::option::of("[a-z0-9 ./_-]{1,32}"),
        blocked in any::<bool>(),
        supplied_apply in prop::option::of(any::<bool>()),
    ) {
        let serialized_action = serde_json::to_value(action).unwrap();
        prop_assert_eq!(&serialized_action, action.as_str());
        prop_assert_eq!(action.to_string(), action.as_str());
        let round_trip: FleetPlanAction = serde_json::from_value(serialized_action).unwrap();
        prop_assert_eq!(round_trip, action);

        let mut json = serde_json::json!({
            "action": action.as_str(),
            "host": host,
            "runner": runner,
            "reason": reason,
            "command": command,
            "blocked": blocked,
        });
        if let Some(apply) = supplied_apply {
            json["apply"] = serde_json::json!(apply);
        }
        let item: PlanItem = serde_json::from_value(json).unwrap();
        prop_assert_eq!(item.action, action);
        prop_assert_eq!(item.apply, action.is_apply());
        prop_assert_eq!(item.is_runnable(), action.is_apply() && !blocked);

        let full = serde_json::to_value(&item).unwrap();
        let mut expected_parity = full.clone();
        expected_parity.as_object_mut().unwrap().remove("apply");
        prop_assert_eq!(parity::plan(&[item]), serde_json::Value::Array(vec![expected_parity]));
    }

    #[test]
    fn label_drift_returns_sorted_disjoint_exact_differences(
        desired in prop::collection::vec(prop::sample::select(vec!["fleet", "macos-build", "xcode", "gui", "extra"]), 0..6),
        github_labels in prop::collection::btree_set(prop::sample::select(vec!["self-hosted", "fleet", "macos-build", "xcode", "extra"]), 0..6),
        custom_labels in prop::collection::btree_set(prop::sample::select(vec!["fleet", "macos-build", "xcode", "gui", "extra", "rogue"]), 0..6),
    ) {
        let desired_strings: Vec<String> = desired.iter().map(|s| (*s).to_string()).collect();
        let mut gh = GithubRunner::new(1, "r", "online", false, &github_labels.iter().copied().collect::<Vec<_>>(), Some(true));
        gh.custom_labels = custom_labels.iter().map(|s| (*s).to_string()).collect();
        let (missing, unexpected) = label_drift(&desired_strings, &gh);

        let desired_set: BTreeSet<&str> = desired.iter().copied().collect();
        let missing_set: BTreeSet<&str> = missing.iter().map(String::as_str).collect();
        let unexpected_set: BTreeSet<&str> = unexpected.iter().map(String::as_str).collect();

        prop_assert!(missing.windows(2).all(|w| w[0] < w[1]));
        prop_assert!(unexpected.windows(2).all(|w| w[0] < w[1]));
        prop_assert!(missing_set.is_disjoint(&unexpected_set));
        for label in &missing_set {
            prop_assert!(desired_set.contains(label) && !github_labels.contains(label));
        }
        for label in &unexpected_set {
            prop_assert!(custom_labels.contains(label) && !desired_set.contains(label));
        }
    }

    #[test]
    fn desired_plan_and_status_obey_safety_invariants_across_snapshot_states(
        has_group in any::<bool>(),
        policy_error in prop::option::of(Just("public repositories allowed")),
        github_error in prop::option::of(Just("token expired")),
        host_error in prop::option::of(Just("ssh timeout")),
        gh in prop::option::of(arb_github_runner("studio-01".into())),
        local in prop::option::of(arb_local_runner("studio-01".into(), "~/gh-runners/acme/runner-01".into())),
        old_gh in prop::option::of(arb_github_runner("old-studio-01".into())),
        old_local in prop::option::of(arb_local_runner("old-studio-01".into(), "~/actions-runner".into())),
    ) {
        let mut inventory = example_inventory();
        if !has_group {
            inventory.organization.runner_group = None;
        }
        let (host, runner) = studio(&inventory);
        let legacy = runner.replaces.as_ref().unwrap();
        let mut snap = FleetSnapshot::default();
        if let Some(e) = policy_error {
            snap.policy_errors.push(e.into());
        }
        snap.github_error = github_error.map(str::to_string);
        if let Some(e) = host_error {
            snap.host_errors.insert(host.id.clone(), e.into());
        }
        if let Some(g) = &gh {
            snap.github.insert(runner.name.clone(), g.clone());
        }
        if let Some(l) = &local {
            snap.local.insert(runner.name.clone(), l.clone());
        }
        if let Some(g) = &old_gh {
            let mut g = g.clone();
            g.name = legacy.name.clone();
            snap.github.insert(legacy.name.clone(), g);
        }
        if let Some(l) = &old_local {
            let mut l = l.clone();
            l.name = legacy.name.clone();
            l.path = legacy.directory.clone();
            snap.local.insert(legacy.name.clone(), l);
        }

        let plan = generate_plan(&inventory, &snap, Some(&host.id), Some(&runner.name)).unwrap();
        for item in &plan {
            prop_assert_eq!(item.apply, item.action.is_apply());
            prop_assert_eq!(item.is_runnable(), item.apply && !item.blocked);
        }

        // Policy errors emit HardenGroup iff a runner group is configured.
        let harden = plan.iter().find(|i| i.action == FleetPlanAction::HardenGroup);
        prop_assert_eq!(harden.is_some(), has_group && policy_error.is_some());
        if let Some(h) = harden {
            prop_assert!(h.blocked && !h.apply && h.host == "control");
        }

        let runner_items: Vec<&PlanItem> = plan.iter().filter(|i| i.runner == runner.name).collect();
        let legacy_items: Vec<&PlanItem> = plan.iter().filter(|i| i.runner == legacy.name).collect();
        let read_failed = github_error.is_some() || host_error.is_some();

        if read_failed {
            // A failed read is never an empty answer: always blocked Inspect, never an apply step.
            prop_assert_eq!(runner_items.len(), 1);
            prop_assert_eq!(runner_items[0].action, FleetPlanAction::Inspect);
            prop_assert!(runner_items[0].blocked && !runner_items[0].apply);
        } else {
            let configured = local.as_ref().filter(|l| l.configured);
            match (&gh, configured) {
                (None, None) => {
                    prop_assert_eq!(runner_items.len(), 1);
                    prop_assert_eq!(runner_items[0].action, FleetPlanAction::Install);
                    prop_assert!(runner_items[0].is_runnable());
                }
                (None, Some(_)) => {
                    prop_assert_eq!(runner_items.len(), 1);
                    prop_assert_eq!(runner_items[0].action, FleetPlanAction::RepairRegistration);
                    prop_assert!(runner_items[0].blocked);
                }
                (Some(_), None) => {
                    prop_assert_eq!(runner_items.len(), 1);
                    prop_assert_eq!(runner_items[0].action, FleetPlanAction::RecoverLocal);
                    prop_assert!(runner_items[0].blocked);
                }
                (Some(g), Some(l)) => {
                    let actions: Vec<FleetPlanAction> = runner_items.iter().map(|i| i.action).collect();
                    let (missing, unexpected) = label_drift(&host.labels_for(runner), g);
                    prop_assert_eq!(
                        actions.contains(&FleetPlanAction::ReconcileLabels),
                        !missing.is_empty() || !unexpected.is_empty()
                    );
                    prop_assert_eq!(
                        actions.contains(&FleetPlanAction::AssignGroup),
                        has_group && g.in_desired_group == Some(false)
                    );
                    prop_assert_eq!(
                        actions.contains(&FleetPlanAction::InspectGroup),
                        has_group && g.in_desired_group.is_none()
                    );
                    if !is_active(&l.service_state) {
                        if g.busy {
                            prop_assert!(actions.contains(&FleetPlanAction::PreserveService));
                            prop_assert!(!actions.contains(&FleetPlanAction::StartService));
                        } else {
                            prop_assert!(actions.contains(&FleetPlanAction::StartService));
                            prop_assert!(!actions.contains(&FleetPlanAction::PreserveService));
                        }
                    } else if g.status != "online" {
                        prop_assert!(actions.contains(&FleetPlanAction::InspectOffline));
                    }
                    if actions == [FleetPlanAction::NoChange] {
                        prop_assert!(missing.is_empty() && unexpected.is_empty());
                        prop_assert!(!has_group || g.in_desired_group == Some(true));
                        prop_assert!(is_active(&l.service_state) && g.status == "online");
                    }
                }
            }
        }

        // Legacy migration safety: RetireLegacy is ONLY allowed when reads succeeded, replacement is
        // online + idle + configured + active, legacy exists, and legacy is not busy.
        let legacy_present = old_gh.is_some() || old_local.as_ref().is_some_and(|l| l.configured);
        if !legacy_present {
            prop_assert!(legacy_items.is_empty());
        } else {
            prop_assert_eq!(legacy_items.len(), 1);
            let replacement_ready = !read_failed
                && gh.as_ref().is_some_and(|g| g.status == "online" && !g.busy)
                && local.as_ref().is_some_and(|l| l.configured && l.service_active());
            let legacy_busy = old_gh.as_ref().is_some_and(|g| g.busy);
            if replacement_ready && !legacy_busy {
                prop_assert_eq!(legacy_items[0].action, FleetPlanAction::RetireLegacy);
                prop_assert!(!legacy_items[0].blocked);
                prop_assert!(legacy_items[0].reason.contains(&legacy.directory));
                let expected_cmd = format!("bin/fleet retire {} --runner {}", host.id, runner.name);
                prop_assert_eq!(legacy_items[0].command.as_deref(), Some(expected_cmd.as_str()));
            } else {
                prop_assert_eq!(legacy_items[0].action, FleetPlanAction::PreserveLegacy);
                prop_assert!(legacy_items[0].blocked);
            }
        }

        // Status rows never report in-sync on a failed read and degrade failed sources to "unknown".
        let rows = build_status_rows(&inventory, &snap, Some(&host.id)).unwrap();
        let row = rows.iter().find(|r| r.runner == runner.name).unwrap();
        if github_error.is_some() {
            prop_assert_eq!(&row.github_state, "unknown");
            prop_assert_eq!(row.busy, None);
            prop_assert_ne!(&row.drift, "in sync");
        }
        if host_error.is_some() {
            prop_assert_eq!(row.service_state.as_deref(), Some("unknown"));
            prop_assert_ne!(&row.drift, "in sync");
        }
    }
}

/// Regression pin for shrunk proptest counterexample (seed:
/// `cc 22722e3af8d69e9771df846bf0b6b0cef3d2e63d772265490dde7955a813d165`):
/// a host read error must block legacy retirement even when snapshot maps still contain entries.
#[test]
fn failed_host_read_never_plans_retire_legacy_even_with_stale_entries() {
    let inventory = example_inventory();
    let (host, runner) = studio(&inventory);
    let legacy = runner.replaces.as_ref().unwrap();
    let mut snap = snapshot(
        vec![
            gr(&runner.name, "online", false, &[], Some(true)),
            gr(&legacy.name, "online", false, &[], Some(true)),
        ],
        vec![LocalRunner::new(
            &runner.name,
            &host.runner_path(runner),
            true,
            "active",
            None,
        )],
    );
    snap.host_errors.insert(host.id.clone(), "ssh timeout".into());
    let plan = generate_plan(&inventory, &snap, Some(&host.id), Some(&runner.name)).unwrap();
    assert_eq!(plan[0].action, FleetPlanAction::Inspect);
    assert!(plan[0].blocked);
    assert_eq!(plan[1].action, FleetPlanAction::PreserveLegacy);
    assert!(plan[1].blocked);
}

#[test]
fn unknown_runner_selection_is_an_error() {
    let inventory = example_inventory();
    let e = generate_plan(&inventory, &FleetSnapshot::default(), Some("studio"), Some("nope")).unwrap_err();
    assert_eq!(e.0, "desired runner 'nope' is not selected");
    let e = generate_plan(&inventory, &FleetSnapshot::default(), Some("nope"), None).unwrap_err();
    assert_eq!(e.0, "unknown or disabled host: nope");
}

#[test]
fn an_empty_runner_selection_selects_every_runner() {
    let inventory = example_inventory();
    let snap = FleetSnapshot::default();
    assert_eq!(
        generate_plan(&inventory, &snap, Some("studio"), Some("")).unwrap(),
        generate_plan(&inventory, &snap, Some("studio"), None).unwrap()
    );
}

#[test]
fn plan_json_rejects_unknown_action_vocabulary() {
    let json = serde_json::json!({
        "action": "install-unreviewed", "apply": false, "host": "test", "runner": "test-01",
        "reason": "service stopped", "command": null, "blocked": true,
    });
    let e = serde_json::from_value::<PlanItem>(json).unwrap_err();
    assert!(e.to_string().starts_with("unknown variant `install-unreviewed`"), "{e}");
}

#[test]
fn unmanaged_github_runner_is_visible_in_full_status() {
    let inventory = example_inventory();
    let snap = snapshot(
        vec![GithubRunner::new(
            99,
            "mystery",
            "offline",
            false,
            &["self-hosted"],
            Some(false),
        )],
        vec![],
    );
    let rows = build_status_rows(&inventory, &snap, None).unwrap();
    let unmanaged = rows.iter().find(|r| r.runner == "mystery").unwrap();
    assert_eq!(unmanaged.drift, "unmanaged");
    assert_eq!(unmanaged.host, None);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Whatever GitHub and the machine report, a watched runner's plan is one step that can't run and
    /// names no command, and it is quiet exactly when the status row says the runner is in sync.
    #[test]
    fn a_watched_system_service_never_gets_a_step_that_runs(
        has_group in any::<bool>(),
        gh in prop::option::of(arb_github_runner("ci-01".into())),
        local in prop::option::of(arb_local_runner("ci-01".into(), "/Users/ci/actions-runners/cad/actions-runner".into())),
    ) {
        let mut inventory = watched_inventory();
        if !has_group {
            inventory.organization.runner_group = None;
        }
        let snap = snapshot(gh.into_iter().collect(), local.into_iter().collect());
        let plan = generate_plan(&inventory, &snap, Some("test"), Some("ci-01")).unwrap();
        prop_assert_eq!(plan.len(), 1);
        let step = &plan[0];
        prop_assert!(!step.apply && step.command.is_none());
        let rows = build_status_rows(&inventory, &snap, Some("test")).unwrap();
        let row = rows.iter().find(|r| r.runner == "ci-01").unwrap();
        let in_sync = row.drift == "in sync";
        // Only a read says a service isn't loaded.
        prop_assert_eq!(row.drift.contains("not loaded"), snap.local.get("ci-01").is_some_and(|l| !l.configured));
        prop_assert_eq!(row.service_state.as_deref() == Some("unknown"), snap.local.is_empty());
        prop_assert_eq!(step.action == FleetPlanAction::NoChange, in_sync, "{}", step.reason);
        prop_assert_eq!(step.blocked, !in_sync);
    }
}
