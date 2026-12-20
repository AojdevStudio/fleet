//! Small fixed fixtures shared by the example and planted-bug tests.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};

use fleet_sched::core::{
    Allowed, Arch, BytesPerSec, Capability, ClassName, ClassSpec, ClassTable, Config, Demand, DurationMs, HealthLimits,
    IdempotencyKey, Interval, JobSpec, LoadPerCore, MachineId, MachineSpec, Mib, MilliCores, Needs, Observation, Os,
    Permille, PlacementMode, Policy, Pressure, Principal, Priority, RetryClass, Scope, SpeedFactor, Split, Submitter,
    TrustClass, Usage, Volume,
};

use crate::generate::WORK;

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
        trust: TrustClass::Trusted,
        placement: PlacementMode::Automatic,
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
        trust: TrustClass::Trusted,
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

/// A Linux machine and a Mac with the fixture classes and policy.
pub fn config() -> Config {
    let machines = [machine("linux", Os::Linux, &[]), machine("mac", Os::Macos, &["xcode"])];
    Config {
        policy: policy(),
        classes: classes(),
        machines: machines.into_iter().map(|spec| (spec.id.clone(), spec)).collect(),
        hosts: BTreeMap::new(),
    }
}
