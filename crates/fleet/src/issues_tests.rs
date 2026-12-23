use super::cleared::ClearStore;
use super::*;
use crate::desired::model::{DoctorCheck, PlanItem};
use crate::machine_diagnostics::{DiagnosticGroup, MachineDiagnostic, MachineDiagnostics};
use crate::model::MachineConnection;
use crate::monitoring::{FleetMachineAlert, FleetMonitoring};
use chrono::Utc;

/// One connected demo machine with no findings of its own.
fn one_machine() -> FleetView {
    let now = Utc::now();
    let (config, observations) = crate::demo::dataset(now);
    let mut view = crate::derive::derive(
        &config,
        &observations,
        &crate::demo_desired::plan_inputs(now),
        now,
        DataSource::Live,
    );
    view.machines.truncate(1);
    view.unmatched_runners.clear();
    view.queue.jobs.clear();
    view.monitoring = FleetMonitoring::default();
    let machine = &mut view.machines[0];
    machine.desired = None;
    machine.runners.clear();
    machine.connection = MachineConnection::Connected { checked_at: now };
    view
}

fn warn(id: &str) -> MachineDiagnostic {
    MachineDiagnostic {
        id: id.into(),
        group: DiagnosticGroup::System,
        title: id.into(),
        status: DiagnosticStatus::Warn,
        value: "warning".into(),
        detail: "evidence".into(),
    }
}

fn set_diagnostics(view: &mut FleetView, checks: Vec<MachineDiagnostic>) {
    view.machines[0].diagnostics = Some(MachineDiagnostics {
        as_of: Utc::now(),
        stale: false,
        checks,
    });
}

fn set_disk_alert(view: &mut FleetView, mounts: &[&str], detail: &str) {
    let machine = &mut view.machines[0];
    let alert = FleetMachineAlert {
        id: "disk".into(),
        machine_key: machine.preferences_key(),
        machine_name: machine.display_name.clone(),
        kind: FleetAlertKind::LowDisk,
        since: Utc::now(),
        detail: detail.into(),
        mounts: mounts.iter().map(|m| (*m).into()).collect(),
        stale: false,
        muted: false,
    };
    machine.monitoring.alerts = vec![alert.clone()];
    view.monitoring.alerts = vec![alert];
}

/// Rebuild findings with the store's clears, then let the store drop stale clears,
/// as the poller does on each tick.
fn tick(view: &mut FleetView, store: &mut ClearStore) {
    attach(view, |i| store.is_cleared(i));
    store.observe(view);
    store.save_expired().unwrap();
    attach(view, |i| store.is_cleared(i));
}

fn issue<'a>(view: &'a FleetView, id: &str) -> &'a FleetIssue {
    view.issues.iter().find(|i| i.id == id).unwrap()
}

#[test]
fn alerts_replace_duplicate_disk_and_offline_findings_but_keep_other_diagnostics() {
    let mut view = one_machine();
    set_diagnostics(&mut view, vec![warn("disk-space"), warn("sleep")]);
    set_disk_alert(&mut view, &["/"], "Low disk space");
    view.machines[0].monitoring.alerts[0].stale = true;
    view.machines[0].monitoring.alerts[0].muted = true;
    view.monitoring.alerts[0].stale = true;
    view.monitoring.alerts[0].muted = true;
    attach(&mut view, |_| false);
    let diagnostic = view.issues.iter().find(|i| i.category == Diagnostic).unwrap();
    assert_eq!(diagnostic.detail, "sleep: warning");
    assert_eq!(view.issues.iter().filter(|i| i.category == Alert).count(), 1);
    let alert = view.issues.iter().find(|i| i.category == Alert).unwrap();
    assert!(alert.stale && alert.muted);
    assert_eq!(view.summary.attention as usize, view.issues.len());
    view.machines[0].connection = MachineConnection::Offline { last_seen: None };
    view.machines[0].monitoring.alerts[0].kind = FleetAlertKind::Offline;
    view.monitoring.alerts[0].kind = FleetAlertKind::Offline;
    attach(&mut view, |_| false);
    assert!(
        !view
            .issues
            .iter()
            .any(|i| matches!(i.category, Diagnostic | Connection))
    );
}

#[test]
fn a_cleared_item_comes_back_when_its_problem_changes() {
    let mut view = one_machine();
    let mut store = ClearStore::in_memory(Default::default());
    set_diagnostics(&mut view, vec![warn("power-recovery")]);
    tick(&mut view, &mut store);
    let id = format!("{}:diagnostics", view.machines[0].id);
    store.clear(issue(&view, &id)).unwrap();
    tick(&mut view, &mut store);
    assert!(issue(&view, &id).cleared);
    assert_eq!(view.summary.attention, 0);

    set_diagnostics(&mut view, vec![warn("power-recovery"), warn("power-sleep")]);
    tick(&mut view, &mut store);
    assert!(!issue(&view, &id).cleared);
    // The old problem returning is a change too: the clear was dropped.
    set_diagnostics(&mut view, vec![warn("power-recovery")]);
    tick(&mut view, &mut store);
    assert!(!issue(&view, &id).cleared);
}

#[test]
fn a_cleared_queue_finding_comes_back_when_its_stuck_reason_changes() {
    let now = Utc::now();
    let (config, observations) = crate::demo::dataset(now);
    let mut view = crate::derive::derive(
        &config,
        &observations,
        &crate::demo_desired::plan_inputs(now),
        now,
        DataSource::Live,
    );
    let mut store = ClearStore::in_memory(Default::default());
    tick(&mut view, &mut store);
    let id = "queue:acme-demo:9007";
    store.clear(issue(&view, id)).unwrap();
    tick(&mut view, &mut store);
    assert!(issue(&view, id).cleared);

    let job = view.queue.jobs.iter_mut().find(|j| j.job.id == 9007).unwrap();
    job.stuck.as_mut().unwrap().reason = crate::model::QueueStuckReason::NoLabelMatch;
    tick(&mut view, &mut store);
    assert!(!issue(&view, id).cleared);
}

#[test]
fn a_cleared_runner_group_finding_comes_back_when_its_policy_violations_change() {
    let unsafe_group = |violations: &str| {
        let reason = format!("runner group 'trusted' is unsafe: {violations}");
        vec![PlanItem::new(FleetPlanAction::HardenGroup, "control", "trusted", reason).blocked()]
    };
    let mut view = one_machine();
    let mut store = ClearStore::in_memory(Default::default());
    view.plan.control = unsafe_group("public repositories must be disabled");
    tick(&mut view, &mut store);
    store.clear(issue(&view, "control:0")).unwrap();
    for _ in 0..2 {
        tick(&mut view, &mut store);
        assert!(issue(&view, "control:0").cleared);
    }

    view.plan.control = unsafe_group("workflow access must include all workflows in private repositories");
    tick(&mut view, &mut store);
    assert!(!issue(&view, "control:0").cleared);
}

#[test]
fn a_new_reading_of_the_same_problem_stays_cleared() {
    let mut view = one_machine();
    let mut store = ClearStore::in_memory(Default::default());
    set_disk_alert(&mut view, &["/"], "/: 5.7% free (13.0 GiB of 228.2 GiB).");
    tick(&mut view, &mut store);
    let id = issue(&view, "alert:disk").id.clone();
    store.clear(issue(&view, &id)).unwrap();

    set_disk_alert(&mut view, &["/"], "/: 4.1% free (9.4 GiB of 228.2 GiB).");
    tick(&mut view, &mut store);
    assert!(issue(&view, &id).cleared);
    assert_eq!(view.summary.attention, 0);

    set_disk_alert(
        &mut view,
        &["/", "/data"],
        "/, /data: 4.1% free (9.4 GiB of 228.2 GiB).",
    );
    tick(&mut view, &mut store);
    assert!(!issue(&view, &id).cleared);
}

#[test]
fn a_cleared_item_comes_back_when_it_returns_after_going_away() {
    let mut view = one_machine();
    let mut store = ClearStore::in_memory(Default::default());
    set_diagnostics(&mut view, vec![warn("power-recovery")]);
    tick(&mut view, &mut store);
    let id = format!("{}:diagnostics", view.machines[0].id);
    store.clear(issue(&view, &id)).unwrap();

    set_diagnostics(&mut view, vec![]);
    tick(&mut view, &mut store);
    set_diagnostics(&mut view, vec![warn("power-recovery")]);
    tick(&mut view, &mut store);
    assert!(!issue(&view, &id).cleared);
}

#[test]
fn only_a_fresh_read_counts_as_the_problem_going_away() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cleared-issues.json");
    let mut view = one_machine();
    set_diagnostics(&mut view, vec![warn("power-recovery")]);
    attach(&mut view, |_| false);
    let id = format!("{}:diagnostics", view.machines[0].id);
    ClearStore::load(path.clone()).clear(issue(&view, &id)).unwrap();

    // After a restart, before the first read.
    let mut store = ClearStore::load(path.clone());
    let mut starting = view.clone();
    starting.machines[0].diagnostics = None;
    starting.machines[0].connection = MachineConnection::Pending;
    tick(&mut starting, &mut store);
    // A stale read hides the warning without saying it is fixed.
    let mut stale = view.clone();
    stale.machines[0].connection = MachineConnection::Stale {
        checked_at: Utc::now(),
        reason: "The last read failed.".into(),
    };
    tick(&mut stale, &mut store);
    tick(&mut view, &mut store);
    assert!(issue(&view, &id).cleared);

    // After a restart, the first fresh read shows it fixed. Then it returns.
    let mut store = ClearStore::load(path);
    set_diagnostics(&mut view, vec![]);
    tick(&mut view, &mut store);
    set_diagnostics(&mut view, vec![warn("power-recovery")]);
    tick(&mut view, &mut store);
    assert!(!issue(&view, &id).cleared);
}

#[test]
fn alerts_and_tailscale_count_as_gone_only_when_their_source_says_so() {
    let mut view = one_machine();
    let mut store = ClearStore::in_memory(Default::default());
    set_disk_alert(&mut view, &["/"], "/: 5.7% free.");
    view.tailnet.local_online = Some(false);
    tick(&mut view, &mut store);
    store.clear(issue(&view, "alert:disk")).unwrap();
    store.clear(issue(&view, "tailnet-offline")).unwrap();

    // A broken inventory lists no machines, so no alerts. Tailscale isn't read yet.
    let mut broken = view.clone();
    broken.plan.organization = None;
    broken.machines.clear();
    broken.monitoring.alerts.clear();
    broken.tailnet.local_online = None;
    tick(&mut broken, &mut store);
    tick(&mut view, &mut store);
    assert!(issue(&view, "alert:disk").cleared);
    assert!(issue(&view, "tailnet-offline").cleared);

    let mut recovered = view.clone();
    recovered.machines[0].monitoring.alerts.clear();
    recovered.monitoring.alerts.clear();
    recovered.tailnet.local_online = Some(true);
    tick(&mut recovered, &mut store);
    tick(&mut view, &mut store);
    assert!(!issue(&view, "alert:disk").cleared);
    assert!(!issue(&view, "tailnet-offline").cleared);
}

#[test]
fn unreadable_history_does_not_count_as_an_alert_going_away() {
    let mut view = one_machine();
    let mut store = ClearStore::in_memory(Default::default());
    set_disk_alert(&mut view, &["/"], "/: 5.7% free.");
    tick(&mut view, &mut store);
    store.clear(issue(&view, "alert:disk")).unwrap();
    let mut unreadable = view.clone();
    unreadable.machines[0].monitoring.alerts.clear();
    unreadable.monitoring.alerts.clear();
    unreadable.monitoring.storage_error = Some("Couldn't read machine history.".into());
    tick(&mut unreadable, &mut store);
    tick(&mut view, &mut store);
    assert!(issue(&view, "alert:disk").cleared);
}

#[test]
fn history_advice_moves_the_file_aside_only_when_it_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut view = one_machine();
    let broken = dir.path().join("monitoring.json");
    std::fs::write(&broken, "not json").unwrap();
    let unreadable = crate::monitoring::MonitorStore::load(broken).storage_error.unwrap();
    let blocked = dir.path().join("history.json");
    let mut store = crate::monitoring::MonitorStore::load(blocked.clone());
    // A directory at the destination makes the save fail.
    std::fs::create_dir(&blocked).unwrap();
    store.maintenance(&view.machines[0], None, Utc::now()).unwrap_err();
    let unwritable = store.storage_error.unwrap();
    assert!(unwritable.contains(&blocked.display().to_string()), "{unwritable}");

    for (error, advice) in [
        (unreadable, "Move the history file"),
        (unwritable, "Fix the write error"),
    ] {
        view.monitoring.storage_error = Some(error);
        attach(&mut view, |_| false);
        let action = &issue(&view, "monitoring-storage").action;
        assert!(action.starts_with(advice), "{action}");
    }
}

#[cfg(unix)]
#[test]
fn a_failed_save_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut view = one_machine();
    set_disk_alert(&mut view, &["/"], "/: 5.7% free.");
    let mut store = ClearStore::load(dir.path().join("cleared-issues.json"));
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    tick(&mut view, &mut store);
    let failed = store.clear(issue(&view, "alert:disk"));
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(failed.is_err());
    tick(&mut view, &mut store);
    assert!(!issue(&view, "alert:disk").cleared);
}

#[cfg(unix)]
#[test]
fn a_recovery_the_app_showed_counts_when_its_save_fails() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut view = one_machine();
    set_disk_alert(&mut view, &["/"], "/: 5.7% free.");
    let mut store = ClearStore::load(dir.path().join("cleared-issues.json"));
    tick(&mut view, &mut store);
    store.clear(issue(&view, "alert:disk")).unwrap();
    let mut recovered = view.clone();
    recovered.machines[0].monitoring.alerts.clear();
    recovered.monitoring.alerts.clear();
    attach(&mut recovered, |i| store.is_cleared(i));
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    store.observe(&recovered);
    let failed = store.save_expired();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(failed.is_err());

    attach(&mut view, |i| store.is_cleared(i));
    assert!(!issue(&view, "alert:disk").cleared);
    tick(&mut view, &mut store);
    assert!(!issue(&view, "alert:disk").cleared);
    assert!(!ClearStore::load(dir.path().join("cleared-issues.json")).is_cleared(issue(&view, "alert:disk")));
}

#[test]
fn clears_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cleared-issues.json");
    let mut view = one_machine();
    set_disk_alert(&mut view, &["/"], "/: 5.7% free.");
    attach(&mut view, |_| false);
    ClearStore::load(path.clone())
        .clear(issue(&view, "alert:disk"))
        .unwrap();

    let mut store = ClearStore::load(path.clone());
    tick(&mut view, &mut store);
    assert!(issue(&view, "alert:disk").cleared);

    store.restore("alert:disk").unwrap();
    tick(&mut view, &mut ClearStore::load(path));
    assert!(!issue(&view, "alert:disk").cleared);
}

#[test]
fn a_saved_file_that_cannot_be_read_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cleared-issues.json");
    std::fs::write(&path, b"not json").unwrap();
    let mut view = one_machine();
    set_disk_alert(&mut view, &["/"], "/: 5.7% free.");
    attach(&mut view, |_| false);
    let error = ClearStore::load(path.clone())
        .clear(issue(&view, "alert:disk"))
        .unwrap_err();
    assert!(error.contains("The file was kept."), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), b"not json");
}

#[test]
fn every_finding_says_what_to_do() {
    let now = Utc::now();
    let (config, observations) = crate::demo::dataset(now);
    let demo = crate::derive::derive(
        &config,
        &observations,
        &crate::demo_desired::plan_inputs(now),
        now,
        DataSource::Demo,
    );
    let mut actions: Vec<(String, String)> = demo.issues.iter().map(|i| (i.id.clone(), i.action.clone())).collect();

    let mut view = one_machine();
    view.plan.inventory_error = Some("bad".into());
    view.plan.github_error = Some("bad".into());
    view.plan.checks_error = Some("bad".into());
    view.tailnet.error = Some("bad".into());
    view.monitoring.storage_error = Some("bad".into());
    set_disk_alert(&mut view, &["/"], "low");
    let ids = [
        "tailscale-state",
        "tailscale-unattended",
        "tailscale-startup",
        "power-sleep",
        "power-recovery",
        "power-hibernate",
        "power-idle",
        "disk-space",
        "runner:a",
        "unknown",
    ];
    set_diagnostics(&mut view, ids.iter().map(|id| warn(id)).collect());
    attach(&mut view, |_| false);
    actions.extend(view.issues.iter().map(|i| (i.id.clone(), i.action.clone())));

    for detail in [
        "Permission denied (publickey)",
        "no host key known",
        "timed out",
        "set the environment variable referenced by X",
        "anything",
    ] {
        actions.push((detail.into(), rules::ssh(detail, None).action));
    }
    for check in [
        "ssh",
        "prerequisite:git",
        "disk",
        "power",
        "power:ac-sleep",
        "power:ac-display",
        "power:ac-lid",
        "power:connected-standby",
        "service-mode",
        "sudo",
        "administrator",
        "service-identity:svc",
        "autologon",
        "session:user",
        "runner:a",
        "legacy:a",
        "decommission:a",
        "runner-probe",
        "github-auth",
        "inventory",
        "unknown",
    ] {
        for status in [CheckStatus::Warn, CheckStatus::Fail] {
            let advice = rules::doctor(&DoctorCheck::new("host", check, status, "detail"), None);
            actions.push((check.into(), advice.action));
        }
    }
    for action in all_plan_actions() {
        let item = PlanItem::new(action, "host", "runner", "reason");
        actions.push((action.as_str().into(), rules::plan_steps(&[&item]).action));
    }
    let warnings = [
        "The runner is not configured at its inventory path (no .runner file).".to_owned(),
        "Runner service is stopped on the machine.".to_owned(),
    ];
    actions.push(("runner warnings".into(), rules::runner_warnings(&warnings).action));
    use crate::model::QueueStuckReason::*;
    for reason in [
        None,
        Some(OtherRepository),
        Some(NoLabelMatch),
        Some(RunnersOffline),
        Some(WaitedPastLimit),
    ] {
        actions.push((format!("queue {reason:?}"), rules::queue(reason).action));
    }

    let empty: Vec<_> = actions.iter().filter(|(_, a)| a.trim().is_empty()).collect();
    assert!(empty.is_empty(), "findings with no action: {empty:?}");
    assert!(actions.len() > 60);
}

#[test]
fn the_demo_shows_one_cleared_item() {
    let now = Utc::now();
    let (config, observations) = crate::demo::dataset(now);
    let view = crate::derive::derive(
        &config,
        &observations,
        &crate::demo_desired::plan_inputs(now),
        now,
        DataSource::Demo,
    );
    let cleared: Vec<_> = view
        .issues
        .iter()
        .filter(|i| i.cleared)
        .map(|i| i.id.as_str())
        .collect();
    assert_eq!(
        cleared,
        crate::demo::cleared_issues()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
    );
    assert_eq!(view.summary.attention as usize, view.issues.len() - 1);
}

#[test]
fn this_macs_failed_read_never_reads_as_an_ssh_problem() {
    let mut view = one_machine();
    let machine = &mut view.machines[0];
    machine.this_mac = true;
    machine.connection = MachineConnection::Error {
        detail: "permission denied".into(),
    };
    attach(&mut view, |_| false);
    let issue = issue(&view, &format!("{}:connection", view.machines[0].id));
    assert!(issue.title.ends_with(": the local check failed"), "{}", issue.title);
    assert!(issue.action.contains("without SSH"), "{}", issue.action);
    assert!(!view.issues.iter().any(|i| i.title.contains("SSH unavailable")));

    let now = Utc::now();
    let (config, observations) = crate::demo::dataset(now);
    let plan = crate::demo_desired::plan_inputs(now);
    let demo = crate::derive::derive(&config, &observations, &plan, now, DataSource::Live);
    view.machines[0].connection = MachineConnection::Connected { checked_at: now };
    view.machines[0].desired.clone_from(&demo.machines[0].desired);
    let desired = view.machines[0].desired.as_mut().unwrap();
    desired.error = None;
    desired.plan.clear();
    desired.checks = vec![DoctorCheck::new(
        &desired.host.id,
        "runner-probe",
        crate::desired::model::CheckStatus::Fail,
        "probe failed",
    )];
    attach(&mut view, |_| false);
    let check = view
        .issues
        .iter()
        .find(|i| i.id.ends_with(":doctor:runner-probe"))
        .unwrap();
    assert!(check.action.contains("without SSH"), "{}", check.action);
}

/// The demo, with one change to the studio machine's latest SSH read of `studio-1`.
fn demo_with_studio_1(edit: impl FnOnce(&mut crate::desired::model::LocalRunner)) -> FleetView {
    use chrono::TimeZone;
    let now = Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap();
    let (config, mut obs) = crate::demo::dataset(now);
    let report = obs
        .machines
        .get_mut("inv:studio")
        .unwrap()
        .report
        .last_good_mut()
        .unwrap();
    edit(report.value.runners.get_mut("studio-1").unwrap());
    crate::derive::derive(
        &config,
        &obs,
        &crate::demo_desired::plan_inputs(now),
        now,
        DataSource::Live,
    )
}

#[test]
fn a_stopped_runner_is_one_runner_row_not_also_a_diagnostic_warning() {
    let view = demo_with_studio_1(|r| r.service_state = "inactive".into());
    let studio = view.machines.iter().find(|m| m.display_name == "studio").unwrap();
    assert!(matches!(studio.connection, MachineConnection::Connected { .. }));
    let runner_rows: Vec<_> = view
        .issues
        .iter()
        .filter(|i| i.category == Runner && i.title == "studio-1")
        .collect();
    assert_eq!(runner_rows.len(), 1, "{:#?}", view.issues);
    assert!(runner_rows[0].detail.contains("Runner service is inactive"));
    let diagnostics = view
        .issues
        .iter()
        .find(|i| i.id == format!("{}:diagnostics", studio.id));
    assert!(
        diagnostics.is_none_or(|d| !d.detail.contains("studio-1")),
        "{diagnostics:#?}"
    );
}

#[test]
fn a_runner_warning_with_no_runner_row_of_its_own_stays_in_the_diagnostics_row() {
    let mut view = one_machine();
    set_diagnostics(&mut view, vec![warn("runner:BUILD")]);
    attach(&mut view, |_| false);
    let id = format!("{}:diagnostics", view.machines[0].id);
    assert!(issue(&view, &id).detail.contains("runner:BUILD"));
}

#[test]
fn a_runner_row_from_another_read_never_hides_the_diagnostic_warning() {
    use chrono::TimeZone;
    let now = Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap();
    let (config, mut obs) = crate::demo::dataset(now);
    // The machine's SSH read finds studio-1 not configured.
    let report = obs
        .machines
        .get_mut("inv:studio")
        .unwrap()
        .report
        .last_good_mut()
        .unwrap();
    report.value.runners.get_mut("studio-1").unwrap().configured = false;
    let read_at = report.at;
    // A later inventory check probed it earlier as configured but stopped.
    let mut plan = crate::demo_desired::plan_inputs(now);
    plan.host_checked_at
        .insert("studio".into(), read_at + chrono::Duration::seconds(1));
    plan.snapshot
        .as_mut()
        .unwrap()
        .local
        .get_mut("studio-1")
        .unwrap()
        .service_state = "inactive".into();
    let view = crate::derive::derive(&config, &obs, &plan, now, DataSource::Live);
    let studio = view.machines.iter().find(|m| m.display_name == "studio").unwrap();
    let runner = studio.runners.iter().find(|r| r.name == "studio-1").unwrap();
    assert!(!runner.warnings.is_empty(), "{runner:#?}");
    let diagnostics = issue(&view, &format!("{}:diagnostics", studio.id));
    assert!(
        diagnostics.detail.contains("studio-1: Not configured"),
        "{}",
        diagnostics.detail
    );
}

fn all_plan_actions() -> Vec<FleetPlanAction> {
    use FleetPlanAction::*;
    vec![
        Install,
        ReconcileLabels,
        AssignGroup,
        StartService,
        RetireLegacy,
        Decommission,
        Restart,
        Inspect,
        InspectOffline,
        InspectGroup,
        PreserveLegacy,
        PreserveService,
        PreserveDecommission,
        RepairRegistration,
        RecoverLocal,
        HardenGroup,
        NoChange,
    ]
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

    /// Runner Fleet is retired and this app's Apply, Retire and Decommission are off, so no
    /// action names either, whatever command the plan carries.
    #[test]
    fn plan_and_check_actions_never_send_the_user_to_the_retired_runner_fleet(
        action in proptest::sample::select(all_plan_actions()),
        command in proptest::option::of(proptest::sample::select(vec![
            "bin/fleet apply fake-host --runner fake-runner",
            "bin/fleet retire fake-host --runner fake-runner",
            "bin/fleet decommission fake-host --runner fake-runner",
            "bin/fleet logs fake-runner",
        ])),
    ) {
        let mut step = PlanItem::new(action, "fake-host", "fake-runner", "reason");
        if let Some(command) = command {
            step = step.command(command.into());
        }
        let action = rules::plan_steps(&[&step]).action;
        proptest::prop_assert!(!action.contains("bin/fleet") && !action.contains("Runner Fleet"), "{}", action);
        let check = DoctorCheck::new(
            "fake-host",
            "decommission:fake-runner",
            crate::desired::model::CheckStatus::Fail,
            "still configured at /runners/fake; run: bin/fleet decommission fake-host --runner fake-runner",
        );
        let action = rules::doctor(&check, None).action;
        proptest::prop_assert!(!action.contains("command in the detail"), "{}", action);
        let detail = rules::without_retired_command(&check.detail);
        proptest::prop_assert_eq!(detail, "still configured at /runners/fake");
        // Decommission refuses a busy runner, so the hand-made path waits for its job too.
        proptest::prop_assert!(action.contains("no job"), "{}", action);
        // Retire refuses while the replacement has a step left, so the hand-made path waits too.
        let retire = rules::plan_steps(&[&PlanItem::new(FleetPlanAction::RetireLegacy, "fake-host", "fake-old", "reason")]);
        proptest::prop_assert!(retire.action.contains("no steps left"), "{}", retire.action);
        // Apply registers only into a group that passes its policy check, so installing by hand waits too.
        let install = rules::plan_steps(&[&PlanItem::new(FleetPlanAction::Install, "fake-host", "fake-runner", "reason")]);
        proptest::prop_assert!(install.action.contains("policy check"), "{}", install.action);
        // The same guard holds for moving a runner into the group.
        let assign = rules::plan_steps(&[&PlanItem::new(FleetPlanAction::AssignGroup, "fake-host", "fake-runner", "reason")]);
        proptest::prop_assert!(assign.action.contains("policy check"), "{}", assign.action);
        // Retire refuses a legacy runner whose own inventory directory isn't configured.
        proptest::prop_assert!(retire.action.contains("directory"), "{}", retire.action);
        // Decommission refuses a runner whose registration and directory don't match the inventory.
        proptest::prop_assert!(action.contains("registration and directory"), "{}", action);
    }
}

#[test]
fn a_key_refused_through_a_jump_host_never_asks_for_this_macs_key() {
    let refused = "fake-agent@192.0.2.10: Permission denied (publickey).";
    let now = Utc::now();
    let (config, observations) = crate::demo::dataset(now);
    let demo = crate::derive::derive(
        &config,
        &observations,
        &crate::demo_desired::plan_inputs(now),
        now,
        DataSource::Live,
    );
    for jump in [None, Some("fake-bastion")] {
        let mut view = one_machine();
        view.machines[0].desired.clone_from(&demo.machines[0].desired);
        let desired = view.machines[0].desired.as_mut().unwrap();
        desired.plan.clear();
        desired.checks.clear();
        desired.ssh_jump = jump.map(String::from);
        desired.error = Some(refused.into());
        attach(&mut view, |_| false);
        let check = issue(&view, &format!("{}:check", view.machines[0].id)).clone();
        view.machines[0].desired.as_mut().unwrap().error = None;
        view.machines[0].connection = MachineConnection::Error { detail: refused.into() };
        attach(&mut view, |_| false);
        let connection = issue(&view, &format!("{}:connection", view.machines[0].id)).clone();
        for row in [check, connection] {
            match jump {
                Some(jump) => {
                    assert!(!row.action.contains("this Mac's SSH key"), "{}", row.action);
                    assert!(row.action.contains(jump), "{}", row.action);
                }
                None => assert!(row.action.contains("this Mac's SSH key"), "{}", row.action),
            }
        }
    }
}

#[test]
fn only_an_openssh_target_takes_its_jump_host_from_the_ssh_configuration() {
    let now = Utc::now();
    let (config, observations) = crate::demo::dataset(now);
    let mut plan = crate::demo_desired::plan_inputs(now);
    let inventory = crate::demo_desired::inventory();
    let target = |id: &str| inventory.find_host(id).unwrap().ssh_target.clone().unwrap();
    for id in ["studio", "build-linux-01"] {
        plan.ssh_jumps.insert(target(id), "fake-bastion".into());
    }
    let view = crate::derive::derive(&config, &observations, &plan, now, DataSource::Live);
    let jump = |name: &str| {
        let machine = view.machines.iter().find(|m| m.display_name == name).unwrap();
        machine.desired.as_ref().unwrap().ssh_jump.clone()
    };
    assert_eq!(jump("studio").as_deref(), Some("fake-bastion"));
    assert_eq!(
        jump("build-linux-01"),
        None,
        "build-linux-01 connects with tailscale ssh"
    );
}

/// Starting or restarting a watched system service from Fleet is unsafe, so nothing derived from a
/// problem with one says to, and nothing claims to have read its directory.
#[test]
fn no_finding_about_a_watched_service_says_to_start_or_restart_it() {
    use crate::desired::model::Host;
    use chrono::TimeZone;

    let now = Utc.with_ymd_and_hms(2026, 10, 3, 12, 0, 0).unwrap();
    let watch = |host: &mut Host| {
        let runner = host.runners.iter_mut().find(|r| r.name == "studio-1").unwrap();
        runner.system_service = Some("com.example.studio".into());
        runner.directory = "/Users/ci/actions-runners/studio/actions-runner".into();
    };
    for (configured, state, expected) in [
        (true, "inactive", "is not running"),
        (true, "unknown", "couldn't be read"),
        (false, "missing", "is not loaded"),
    ] {
        let (config, mut obs) = crate::demo::dataset(now);
        let machine = obs.machines.get_mut("inv:studio").unwrap();
        watch(&mut machine.target);
        let local = machine
            .report
            .last_good_mut()
            .unwrap()
            .value
            .runners
            .get_mut("studio-1")
            .unwrap();
        local.configured = configured;
        local.service_state = state.into();
        let local = local.clone();
        let mut plan = crate::demo_desired::plan_inputs(now);
        let inventory = plan.inventory.as_mut().unwrap().as_mut().unwrap();
        watch(inventory.hosts.iter_mut().find(|h| h.id == "studio").unwrap());
        plan.snapshot.as_mut().unwrap().local.insert("studio-1".into(), local);

        let view = crate::derive::derive(&config, &obs, &plan, now, DataSource::Live);
        let findings: Vec<_> = view
            .issues
            .iter()
            .filter(|i| i.title == "studio-1" || i.detail.contains("studio-1"))
            .collect();
        let runner = view
            .machines
            .iter()
            .flat_map(|m| &m.runners)
            .find(|r| r.name == "studio-1")
            .unwrap();
        assert_eq!(
            runner.installed == crate::model::Tri::Yes,
            state == "inactive",
            "{state}"
        );
        assert_ne!(runner.installed, crate::model::Tri::No, "{state}");
        let row = findings.iter().find(|i| i.category == Runner).unwrap();
        assert!(row.detail.contains(expected), "{}", row.detail);
        assert!(row.action.contains("only watches it"), "{}", row.action);
        for finding in findings {
            for line in finding
                .action
                .lines()
                .filter(|l| !l.contains(": ") || l.starts_with("studio-1"))
            {
                assert!(!line.contains("Start ") && !line.contains("restart it"), "{line}");
            }
            assert!(!finding.detail.contains(".runner file"), "{}", finding.detail);
        }
    }
}
