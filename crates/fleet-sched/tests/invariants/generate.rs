//! Generators for machines, observations, classes, jobs and views, plus small fixed fixtures.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};

use fleet_sched::core::{
    Allowed, Arch, AttemptId, Bytes, BytesPerSec, Capability, Claim, ClassName, ClassSpec, ClassTable, CommitHash,
    Demand, DurationMs, Fence, FleetView, Gpu, GpuKind, HealthLimits, HostBudget, HostId, IdempotencyKey, Interval,
    JobId, JobRequest, JobSpec, LoadPerCore, MachineId, MachineSpec, MachineView, Mib, MilliCores, Needs, Observation,
    Os, Permille, PlacementMode, Policy, Pressure, Principal, Priority, ProjectName, Quarantine, RepoUrl, Reservation,
    ReservationPhase, RetryClass, Scope, SourceRef, SpeedFactor, Split, Stamped, Submitter, Timestamp, TreeHash,
    TrustClass, Usage, Volume,
};
use proptest::prelude::*;
use proptest::sample::subsequence;

pub const CLASSES: [&str; 3] = ["light", "build", "mac"];
pub const PROJECTS: [&str; 2] = ["alpha", "beta"];
pub const CAPABILITIES: [&str; 3] = ["xcode", "docker", "gpu-tools"];
pub const HOST: &str = "h0";
pub const WORK: &str = "work";
pub const ROOT: &str = "/";
/// A start time far from zero, so ages and deadlines never saturate.
pub const EPOCH: Timestamp = Timestamp(1_000_000_000);

/// The committed case count, unless `PROPTEST_CASES` asks for another.
pub fn config(cases: u32) -> ProptestConfig {
    let base = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_some() {
        base
    } else {
        ProptestConfig { cases, ..base }
    }
}

fn names<T: for<'a> From<&'a str> + Ord + Clone + std::fmt::Debug>(
    items: &'static [&'static str],
) -> impl Strategy<Value = BTreeSet<T>> {
    subsequence(items.to_vec(), 0..=items.len()).prop_map(|picked| picked.into_iter().map(T::from).collect())
}

fn scope<T: for<'a> From<&'a str> + Ord + Clone + std::fmt::Debug>(
    items: &'static [&'static str],
) -> impl Strategy<Value = Scope<T>> {
    prop_oneof![5 => Just(Scope::Any), 1 => names(items).prop_map(Scope::Only)]
}

pub fn os() -> impl Strategy<Value = Os> {
    prop_oneof![Just(Os::Macos), Just(Os::Linux), Just(Os::Windows)]
}

pub fn arch() -> impl Strategy<Value = Arch> {
    prop_oneof![Just(Arch::Arm64), Just(Arch::X86_64)]
}

pub fn trust_class() -> impl Strategy<Value = TrustClass> {
    prop_oneof![Just(TrustClass::Trusted), Just(TrustClass::Disposable)]
}

pub fn placement_mode() -> impl Strategy<Value = PlacementMode> {
    prop_oneof![4 => Just(PlacementMode::Automatic), 1 => Just(PlacementMode::Manual)]
}

prop_compose! {
    pub fn policy()(
        stale in 5_000u64..60_000,
        lease in 2_000u64..30_000,
        margin in 0u64..10_000,
        start in 1_000u64..20_000,
        aging in 1_000u64..30_000,
        hold in 0u64..120_000,
        near in 0u32..500,
    ) -> Policy {
        Policy {
            stale_after: DurationMs(stale),
            lease: DurationMs(lease),
            requeue_margin: DurationMs(margin),
            start_within: DurationMs(start),
            aging_interval: Interval(NonZeroU64::new(aging).expect("the range starts at 1000")),
            hold_after: DurationMs(hold),
            near_best: Permille(near),
        }
    }
}

/// A machine's spec and its total memory. Total memory stays fixed for a machine within a run,
/// so the capacity that invariant 1 measures against does not move under the scheduler.
#[derive(Debug, Clone)]
pub struct Rig {
    pub spec: MachineSpec,
    pub memory_total: Mib,
}

pub fn rig(id: usize) -> impl Strategy<Value = Rig> {
    (
        (
            os(),
            arch(),
            trust_class(),
            placement_mode(),
            1u64..=16,
            0u64..=2000,
            0u64..=4096,
        ),
        (500u32..4000, 512u64..8192, proptest::option::of(0u64..5_000)),
        proptest::option::weighted(
            0.2,
            prop_oneof![
                any::<bool>().prop_map(|unified_memory| Gpu::Metal { unified_memory }),
                (1024u64..24_576).prop_map(|vram| Gpu::Cuda { vram: Mib(vram) }),
            ],
        ),
        names::<Capability>(&CAPABILITIES),
        (scope::<ClassName>(&CLASSES), scope::<ProjectName>(&PROJECTS)),
        (any::<bool>(), 250u32..4000, 1u64..1_000_000_000, 4096u64..65_536),
    )
        .prop_map(
            move |(
                (os, arch, trust, placement, cores, protected_cpu, protected_memory),
                (knee, swap, root_floor),
                gpu,
                capabilities,
                (classes, projects),
                (guest, speed, link, memory_total),
            )| {
                let cores = MilliCores(cores * 1000);
                Rig {
                    spec: MachineSpec {
                        id: MachineId(format!("m{id}")),
                        os,
                        arch,
                        trust,
                        placement,
                        cores,
                        protected: Demand {
                            cpu: MilliCores(protected_cpu.min(cores.0)),
                            memory: Mib(protected_memory),
                            disk: Mib(0),
                        },
                        limits: HealthLimits {
                            load_knee: LoadPerCore(knee),
                            swap_limit: Mib(swap),
                            disk_floors: root_floor
                                .map(|floor| (Volume::from(ROOT), Mib(floor)))
                                .into_iter()
                                .collect(),
                        },
                        gpu,
                        capabilities,
                        allowed: Allowed { classes, projects },
                        physical_host: guest.then(|| HostId::from(HOST)),
                        speed: SpeedFactor(NonZeroU32::new(speed).expect("the range starts at 250")),
                        link: BytesPerSec(NonZeroU64::new(link).expect("the range starts at 1")),
                        work_volume: Volume::from(WORK),
                    },
                    memory_total: Mib(memory_total),
                }
            },
        )
}

pub fn rigs(count: std::ops::RangeInclusive<usize>) -> impl Strategy<Value = Vec<Rig>> {
    count.prop_flat_map(|count| (0..count).map(rig).collect::<Vec<_>>())
}

pub fn host_budgets() -> impl Strategy<Value = BTreeMap<HostId, HostBudget>> {
    proptest::option::weighted(0.85, (1u64..=24, 4096u64..131_072)).prop_map(|budget| {
        budget
            .map(|(cpu, memory)| {
                (
                    HostId::from(HOST),
                    HostBudget {
                        cpu: MilliCores(cpu * 1000),
                        memory: Mib(memory),
                    },
                )
            })
            .into_iter()
            .collect()
    })
}

/// An observation that fits the rig's facts. About three in four are healthy.
pub fn observation(rig: &Rig) -> impl Strategy<Value = Observation> + use<> {
    let knee = rig.spec.limits.load_knee.0;
    let swap = rig.spec.limits.swap_limit.0;
    let cores = rig.spec.cores.0;
    let total = rig.memory_total.0;
    (
        prop_oneof![6 => 0..knee, 1 => knee..knee * 2],
        prop_oneof![6 => 0..swap, 1 => swap..swap * 2],
        prop_oneof![8 => Just(Pressure::Normal), 2 => Just(Pressure::Warning), 1 => Just(Pressure::Critical)],
        (prop_oneof![4 => 0..=cores / 2, 1 => 0..=cores], 0..=cores),
        (prop_oneof![4 => total / 2..=total, 1 => 0..=total], 0..=total),
        (
            proptest::option::weighted(0.97, 0u64..100_000),
            proptest::option::weighted(0.97, 10_000u64..100_000),
        ),
    )
        .prop_map(
            move |(load, swap_used, pressure, (busy, fleet_cpu), (available, fleet_memory), (root, work))| {
                Observation {
                    load_per_core: LoadPerCore(load),
                    busy: MilliCores(busy),
                    memory_total: Mib(total),
                    memory_available: Mib(available),
                    swap_used: Mib(swap_used),
                    pressure,
                    disk_free: [(ROOT, root), (WORK, work)]
                        .into_iter()
                        .filter_map(|(volume, free)| free.map(|free| (Volume::from(volume), Mib(free))))
                        .collect(),
                    fleet_usage: Usage {
                        cpu: MilliCores(fleet_cpu),
                        memory: Mib(fleet_memory),
                    },
                    live: BTreeSet::new(),
                }
            },
        )
}

pub fn demand() -> impl Strategy<Value = Demand> {
    (0u64..4_000, 0u64..8_192, 0u64..10_000).prop_map(|(cpu, memory, disk)| Demand {
        cpu: MilliCores(cpu),
        memory: Mib(memory),
        disk: Mib(disk),
    })
}

pub fn class_spec() -> impl Strategy<Value = ClassSpec> {
    (
        demand(),
        prop_oneof![5 => Just(Scope::Any), 1 => proptest::collection::btree_set(os(), 1..=2).prop_map(Scope::Only)],
        prop_oneof![5 => Just(Scope::Any), 1 => proptest::collection::btree_set(arch(), 1..=1).prop_map(Scope::Only)],
        proptest::option::weighted(0.15, prop_oneof![Just(GpuKind::Metal), Just(GpuKind::Cuda)]),
        proptest::option::weighted(0.2, proptest::sample::select(CAPABILITIES.to_vec())),
        prop_oneof![Just(RetryClass::Idempotent), Just(RetryClass::AtMostOnce)],
        1_000u64..600_000,
    )
        .prop_map(|(demand, os, arch, gpu, capabilities, retry, baseline)| ClassSpec {
            demand,
            needs: Needs {
                os,
                arch,
                gpu,
                capabilities: capabilities.into_iter().map(Capability::from).collect(),
            },
            retry,
            probe: None,
            split: Split::Whole,
            baseline: DurationMs(baseline),
        })
}

pub fn class_table() -> impl Strategy<Value = ClassTable> {
    proptest::collection::vec(class_spec(), CLASSES.len())
        .prop_map(|specs| ClassTable(CLASSES.iter().map(|name| ClassName::from(*name)).zip(specs).collect()))
}

/// A job spec. Keys come from a small pool, so repeated submits share keys.
pub fn job_spec() -> impl Strategy<Value = JobSpec> {
    (
        0usize..6,
        proptest::sample::select(CLASSES.to_vec()),
        trust_class(),
        proptest::option::of(proptest::sample::select(PROJECTS.to_vec())),
        prop_oneof![Just(RetryClass::Idempotent), Just(RetryClass::AtMostOnce)],
        0u8..4,
        proptest::option::weighted(0.3, demand()),
        proptest::option::of(0u64..2_000_000_000),
    )
        .prop_map(
            |(key, class, trust, project, retry, priority, demand_override, bundle)| JobSpec {
                key: IdempotencyKey(format!("k{key}")),
                class: ClassName::from(class),
                trust,
                command: vec!["true".to_owned()],
                source: bundle.map(|bundle| SourceRef {
                    repo: RepoUrl::from("https://example.invalid/repo.git"),
                    commit: CommitHash::from("0000000000000000000000000000000000000001"),
                    tree: TreeHash::from("0000000000000000000000000000000000000002"),
                    bundle: Bytes(bundle),
                }),
                project: project.map(ProjectName::from),
                submitter: Submitter {
                    who: Principal::from("agent"),
                    machine: MachineId::from("client"),
                },
                retry,
                priority: Priority(priority),
                demand_override,
                artifacts: Vec::new(),
            },
        )
}

fn claim() -> impl Strategy<Value = Claim> {
    (0u64..50, 1u64..4, demand(), 0u8..3).prop_map(|(job, fence, demand, kind)| match kind {
        0 => Claim::Hold {
            job: JobId(job),
            demand,
        },
        phase => Claim::Reservation(Reservation {
            attempt: AttemptId {
                job: JobId(job),
                fence: Fence(fence),
            },
            machine: MachineId::from("set-by-view"),
            demand,
            phase: if phase == 1 {
                ReservationPhase::Live
            } else {
                ReservationPhase::Pending { until: EPOCH }
            },
        }),
    })
}

/// A fleet view at a time, with observations of any age and arbitrary claims.
pub fn view() -> impl Strategy<Value = (FleetView, Timestamp)> {
    (policy(), rigs(1..=5), host_budgets(), 0u64..1_000_000)
        .prop_flat_map(|(policy, rigs, hosts, offset)| {
            let now = Timestamp(EPOCH.0 + offset);
            let stale = policy.stale_after.0;
            let machines: Vec<_> = rigs
                .into_iter()
                .map(|rig| {
                    (
                        Just(rig.spec.clone()),
                        proptest::option::weighted(
                            0.9,
                            (observation(&rig), prop_oneof![4 => 0..stale, 1 => stale..stale * 2]),
                        ),
                        proptest::collection::vec(claim(), 0..3),
                        proptest::option::weighted(0.2, (1u64..10, 1u64..3)),
                    )
                })
                .collect();
            (Just(policy), machines, Just(hosts), Just(now))
        })
        .prop_map(|(policy, machines, hosts, now)| {
            let machines = machines
                .into_iter()
                .map(|(spec, observation, claims, quarantine)| {
                    let claims = claims
                        .into_iter()
                        .map(|claim| match claim {
                            Claim::Reservation(reservation) => Claim::Reservation(Reservation {
                                machine: spec.id.clone(),
                                ..reservation
                            }),
                            hold @ Claim::Hold { .. } => hold,
                        })
                        .collect();
                    let observation = observation.map(|(value, age)| Stamped {
                        at: Timestamp(now.0 - age),
                        value,
                    });
                    let quarantines = quarantine
                        .map(|(job, fence)| Quarantine {
                            machine: spec.id.clone(),
                            attempt: AttemptId {
                                job: JobId(job),
                                fence: Fence(fence),
                            },
                            demand: Demand::default(),
                            reason: "cleanup failed".to_owned(),
                            opened_at: EPOCH,
                        })
                        .into_iter()
                        .collect();
                    (
                        spec.id.clone(),
                        MachineView {
                            spec,
                            observation,
                            claims,
                            quarantines,
                        },
                    )
                })
                .collect();
            (
                FleetView {
                    policy,
                    machines,
                    hosts,
                },
                now,
            )
        })
}

/// A job request whose class comes from a generated table.
pub fn job_request() -> impl Strategy<Value = JobRequest> {
    (class_table(), job_spec(), 0u64..100).prop_map(|(table, spec, id)| {
        let class = table
            .get(&spec.class)
            .expect("job_spec picks a class from CLASSES")
            .clone();
        JobRequest {
            id: JobId(id),
            spec,
            class,
        }
    })
}
