//! Each checker must catch a planted bug. Each test plants one bug in a decision, a view or a
//! run, without any switch in the library, and asserts the checker fails. A checker that passes
//! here proves nothing elsewhere.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};

use fleet_sched::core::{
    Allowed, Arch, AttemptId, BytesPerSec, Capability, Claim, ClassName, ClassSpec, ClassTable, Demand, DurationMs,
    Fence, FleetView, HealthLimits, IdempotencyKey, Interval, JobId, JobRequest, JobSpec, LoadPerCore, MachineId,
    MachineSpec, MachineView, Mib, MilliCores, Needs, Observation, Os, Permille, Policy, Pressure, Principal, Priority,
    Reservation, ReservationPhase, RetryClass, Scope, SpeedFactor, Split, Stamped, Submitter, Timestamp, Usage, Volume,
    place,
};

use crate::check;
use crate::generate::{EPOCH, WORK};

pub fn policy() -> Policy {
    Policy {
        stale_after: DurationMs(30_000),
        lease: DurationMs(20_000),
        requeue_margin: DurationMs(5_000),
        start_within: DurationMs(10_000),
        aging_interval: Interval(NonZeroU64::new(10_000).expect("not zero")),
        hold_after: DurationMs(60_000),
        near_best: Permille(200),
    }
}

/// An 8-core machine with 16 GiB, 1 core and 1 GiB protected, that takes any class or project.
pub fn machine(id: &str, os: Os, capabilities: &[&str]) -> MachineSpec {
    MachineSpec {
        id: MachineId::from(id),
        os,
        arch: Arch::Arm64,
        cores: MilliCores(8_000),
        protected: Demand {
            cpu: MilliCores(1_000),
            memory: Mib(1_024),
            disk: Mib(0),
        },
        limits: HealthLimits {
            load_knee: LoadPerCore(2_000),
            swap_limit: Mib(4_096),
            disk_floors: BTreeMap::new(),
        },
        gpu: None,
        capabilities: capabilities.iter().copied().map(Capability::from).collect(),
        allowed: Allowed {
            classes: Scope::Any,
            projects: Scope::Any,
        },
        physical_host: None,
        speed: SpeedFactor(NonZeroU32::new(1_000).expect("not zero")),
        link: BytesPerSec(NonZeroU64::new(100_000_000).expect("not zero")),
        work_volume: Volume::from(WORK),
    }
}

/// An idle, healthy reading of a 16 GiB machine.
pub fn idle() -> Observation {
    Observation {
        load_per_core: LoadPerCore(100),
        busy: MilliCores(0),
        memory_total: Mib(16_384),
        memory_available: Mib(16_384),
        swap_used: Mib(0),
        pressure: Pressure::Normal,
        disk_free: [(Volume::from(WORK), Mib(100_000))].into_iter().collect(),
        fleet_usage: Usage::default(),
        live: BTreeSet::new(),
    }
}

pub fn class(os: Scope<Os>, cpu: u64) -> ClassSpec {
    ClassSpec {
        demand: Demand {
            cpu: MilliCores(cpu),
            memory: Mib(2_048),
            disk: Mib(0),
        },
        needs: Needs {
            os,
            arch: Scope::Any,
            gpu: None,
            capabilities: BTreeSet::new(),
        },
        retry: RetryClass::Idempotent,
        probe: None,
        split: Split::Whole,
        baseline: DurationMs(60_000),
    }
}

pub fn classes() -> ClassTable {
    ClassTable(
        [
            (ClassName::from("build"), class(Scope::Any, 2_000)),
            (ClassName::from("big"), class(Scope::Any, 6_000)),
            (
                ClassName::from("mac"),
                class(Scope::Only([Os::Macos].into_iter().collect()), 2_000),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

pub fn spec(key: &str, class: &str, retry: RetryClass) -> JobSpec {
    JobSpec {
        key: IdempotencyKey::from(key),
        class: ClassName::from(class),
        command: vec!["true".to_owned()],
        source: None,
        project: None,
        submitter: Submitter {
            who: Principal::from("agent"),
            machine: MachineId::from("client"),
        },
        retry,
        priority: Priority(0),
        demand_override: None,
        artifacts: Vec::new(),
    }
}

fn request(id: u64, class_name: &str) -> JobRequest {
    let table = classes();
    let class = table
        .get(&ClassName::from(class_name))
        .expect("the fixture has this class")
        .clone();
    JobRequest {
        id: JobId(id),
        spec: spec(&format!("k{id}"), class_name, RetryClass::Idempotent),
        class,
    }
}

/// A Mac and a Linux machine, both observed at `EPOCH`, and a Windows machine last seen long ago.
fn fleet() -> FleetView {
    let machines = [
        (machine("linux", Os::Linux, &[]), Some(EPOCH)),
        (machine("mac", Os::Macos, &["xcode"]), Some(EPOCH)),
        (machine("old", Os::Windows, &[]), Some(Timestamp(EPOCH.0 - 120_000))),
    ];
    FleetView {
        policy: policy(),
        machines: machines
            .into_iter()
            .map(|(spec, seen)| {
                let observation = seen.map(|at| Stamped { at, value: idle() });
                (
                    spec.id.clone(),
                    MachineView {
                        spec,
                        observation,
                        claims: Vec::new(),
                    },
                )
            })
            .collect(),
        hosts: BTreeMap::new(),
    }
}

#[test]
fn a_portable_build_goes_to_the_machine_with_fewer_unneeded_capabilities() {
    let decision = place(&request(1, "build"), &fleet(), EPOCH);
    assert_eq!(decision.choice, Some(MachineId::from("linux")));
    check::decision(&decision).expect("the real decision keeps every rule");
}

#[test]
fn invariant_2_catches_a_decision_that_picked_a_stale_machine() {
    let mut decision = place(&request(1, "build"), &fleet(), EPOCH);
    decision.choice = Some(MachineId::from("old"));
    assert!(check::chosen_is_fresh(&decision).is_err());
}

#[test]
fn invariant_2_catches_a_decision_that_picked_a_machine_never_observed() {
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("linux"))
        .expect("in the fleet")
        .observation = None;
    let mut decision = place(&request(1, "build"), &view, EPOCH);
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_is_fresh(&decision).is_err());
}

#[test]
fn invariant_3_catches_a_decision_that_picked_an_incompatible_machine() {
    let mut decision = place(&request(1, "mac"), &fleet(), EPOCH);
    assert_eq!(decision.choice, Some(MachineId::from("mac")));
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_is_compatible_and_permitted(&decision).is_err());
}

#[test]
fn invariant_3_catches_a_decision_that_picked_a_machine_set_aside_for_a_project() {
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("linux"))
        .expect("in the fleet")
        .spec
        .allowed
        .projects = Scope::Only(BTreeSet::new());
    let mut decision = place(&request(1, "build"), &view, EPOCH);
    assert_eq!(decision.choice, Some(MachineId::from("mac")));
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_is_compatible_and_permitted(&decision).is_err());
}

#[test]
fn invariant_1_catches_placement_that_forgets_the_ledger() {
    // A scheduler that forgets its ledger places every job against the empty view. The real
    // `place` then fills the Linux machine past its 8 cores, and the checker must say so.
    let empty = fleet();
    let mut ledger = fleet();
    for id in 1..=4 {
        let decision = place(&request(id, "build"), &empty, EPOCH);
        let chosen = decision.choice.expect("the empty fleet has room");
        ledger
            .machines
            .get_mut(&chosen)
            .expect("in the fleet")
            .claims
            .push(Claim::Reservation(Reservation {
                attempt: AttemptId {
                    job: JobId(id),
                    fence: Fence(1),
                },
                machine: chosen,
                demand: request(id, "build").demand(),
                phase: ReservationPhase::Pending { until: EPOCH },
            }));
    }
    assert!(check::no_overcommit(&ledger).is_err());
}

#[test]
fn invariant_1_catches_a_decision_that_chose_a_full_machine() {
    let mut view = fleet();
    view.machines
        .get_mut(&MachineId::from("linux"))
        .expect("in the fleet")
        .claims
        .push(Claim::Hold {
            job: JobId(9),
            demand: Demand {
                cpu: MilliCores(6_000),
                memory: Mib(0),
                disk: Mib(0),
            },
        });
    let mut decision = place(&request(1, "build"), &view, EPOCH);
    assert_ne!(decision.choice, Some(MachineId::from("linux")));
    decision.choice = Some(MachineId::from("linux"));
    assert!(check::chosen_has_room(&decision).is_err());
}

#[test]
fn invariant_10_catches_a_decision_whose_choice_was_edited() {
    let mut decision = place(&request(1, "build"), &fleet(), EPOCH);
    decision.choice = Some(MachineId::from("mac"));
    assert!(check::replays(&decision).is_err());
}

#[test]
fn invariant_10_catches_a_decision_whose_inputs_were_edited() {
    let mut decision = place(&request(1, "build"), &fleet(), EPOCH);
    decision.inputs.now = Timestamp(EPOCH.0 + 1_000_000);
    assert!(check::replays(&decision).is_err());
}
