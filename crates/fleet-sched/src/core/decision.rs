//! The data `place` reads and the decision it returns.

use std::cmp::{Reverse, min};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use super::class::ClassSpec;
use super::ids::{AttemptId, Capability, ClassName, HostId, JobId, MachineId, ProjectName, Volume};
use super::job::JobSpec;
use super::ledger::{Claim, Quarantine};
use super::machine::{Arch, GpuKind, HostBudget, MachineSpec, Observation, Os, Stamped, TrustClass};
use super::policy::Policy;
use super::units::{Demand, DurationMs, LoadPerCore, Mib, MilliCores, Timestamp, Usage};

/// One machine as `place` sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineView {
    /// Its fixed facts.
    pub spec: MachineSpec,
    /// Its newest observation, if it ever reported one.
    pub observation: Option<Stamped<Observation>>,
    /// Capacity already counted against it.
    pub claims: Vec<Claim>,
    /// Open quarantines holding this machine out of placement.
    #[serde(default)]
    pub quarantines: Vec<Quarantine>,
}

impl MachineView {
    /// The sum of every claim on the machine.
    #[must_use]
    pub fn claimed(&self) -> Demand {
        self.claims
            .iter()
            .map(Claim::demand)
            .fold(Demand::default(), |sum, demand| sum + demand)
    }
}

/// Everything `place` reads: the policy, every machine and every physical host's budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetView {
    /// The tunable values.
    pub policy: Policy,
    /// Every machine, by id.
    pub machines: BTreeMap<MachineId, MachineView>,
    /// The budget of each physical host that runs Fleet machines as VMs.
    pub hosts: BTreeMap<HostId, HostBudget>,
}

impl FleetView {
    /// The same view as it would be with no Fleet work on any machine: no claims, and the CPU
    /// and memory that Fleet's own processes use given back. An aged job holds the machine it
    /// would get then.
    #[must_use]
    pub fn without_fleet_work(&self) -> FleetView {
        let mut view = self.clone();
        for machine in view.machines.values_mut() {
            machine.claims.clear();
            if let Some(stamped) = &mut machine.observation {
                let observation = &mut stamped.value;
                observation.busy = observation.busy - observation.fleet_usage.cpu;
                observation.memory_available = min(
                    observation.memory_available + observation.fleet_usage.memory,
                    observation.memory_total,
                );
                observation.fleet_usage = Usage::default();
            }
        }
        view
    }

    /// The sum of the claims of every machine that runs on `host`.
    #[must_use]
    pub fn host_claimed(&self, host: &HostId) -> Demand {
        self.machines
            .values()
            .filter(|machine| machine.spec.physical_host.as_ref() == Some(host))
            .map(MachineView::claimed)
            .fold(Demand::default(), |sum, demand| sum + demand)
    }
}

/// A job as `place` needs it: its spec and the class it was accepted under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRequest {
    /// The job.
    pub id: JobId,
    /// What was submitted.
    pub spec: JobSpec,
    /// The class, as it was when the job was accepted.
    pub class: ClassSpec,
}

impl JobRequest {
    /// The demand the job reserves: its own override, or its class's default.
    #[must_use]
    pub fn demand(&self) -> Demand {
        self.spec.demand_override.unwrap_or(self.class.demand)
    }
}

/// The inputs of one placement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceInputs {
    /// The job.
    pub job: JobRequest,
    /// The fleet as `place` saw it.
    pub view: FleetView,
    /// The time of the placement.
    pub now: Timestamp,
}

/// The record of one placement: its inputs, every machine's verdict, and the choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    /// What `place` read.
    pub inputs: PlaceInputs,
    /// One verdict per machine in the view.
    pub verdicts: BTreeMap<MachineId, Verdict>,
    /// The chosen machine, or `None` when no machine passed.
    pub choice: Option<MachineId>,
}

impl Decision {
    /// The excluded machine that came closest to passing, and what stopped it.
    ///
    /// A machine stopped by a later check came closer. Ties go to the first machine by id.
    #[must_use]
    pub fn closest(&self) -> Option<(&MachineId, &Exclusion)> {
        self.verdicts
            .iter()
            .filter_map(|(machine, verdict)| match verdict {
                Verdict::Excluded(exclusion) => Some((machine, exclusion)),
                Verdict::Eligible(_) => None,
            })
            .max_by_key(|(machine, exclusion)| (exclusion.check(), Reverse(*machine)))
    }
}

/// One machine's verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// The machine passed every check.
    Eligible(Fit),
    /// A check failed. This is the first one that did.
    Excluded(Exclusion),
}

/// How well a job fits a machine that passed every check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fit {
    /// Estimated completion time: source transfer plus run time on this machine.
    pub estimate: DurationMs,
    /// How many of the machine's capabilities the job does not need.
    pub unneeded_capabilities: usize,
    /// CPU left free after this job.
    pub free_cpu: MilliCores,
    /// Memory left free after this job.
    pub free_memory: Mib,
}

/// The admission checks, in the order `place` applies them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Check {
    /// 1. The OS, architecture, GPU kind and capabilities meet the class's needs.
    Compatible,
    /// 2. The machine takes the trust class, allows automatic placement, and permits the class and project.
    Permitted,
    /// 3. The machine has no open quarantine.
    NotQuarantined,
    /// 4. The newest observation is younger than the stale limit.
    Fresh,
    /// 5. Load, swap, pressure and disk are within the machine's limits.
    Healthy,
    /// 6. The CPU fits.
    CpuFits,
    /// 7. The memory fits.
    MemoryFits,
    /// 8. A VM's physical host has room.
    HostFits,
}

/// Why a machine is not compatible with a class.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Incompatibility {
    /// The class does not run on the machine's OS.
    Os(Os),
    /// The class does not run on the machine's architecture.
    Arch(Arch),
    /// The class needs a GPU of this kind and the machine has none.
    Gpu(GpuKind),
    /// The machine lacks these capabilities.
    Capabilities(BTreeSet<Capability>),
}

/// Why a machine does not take a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotPermitted {
    /// The machine's trust class does not match the job's required trust class.
    Trust {
        /// The machine's trust class.
        machine: TrustClass,
        /// The trust class the job requires.
        job: TrustClass,
    },
    /// The machine is set to manual placement only.
    ManualOnly,
    /// The machine does not take this class.
    Class(ClassName),
    /// The machine does not take this project. `None` means the job has no project and the
    /// machine is set aside for named projects.
    Project(Option<ProjectName>),
}

/// Why a machine failed the health check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HealthProblem {
    /// Load per core is at or over the knee.
    Load {
        /// The reading.
        load: LoadPerCore,
        /// The knee.
        knee: LoadPerCore,
    },
    /// Swap in use is at or over the limit.
    Swap {
        /// The reading.
        used: Mib,
        /// The limit.
        limit: Mib,
    },
    /// The kernel reports critical memory pressure.
    PressureCritical,
    /// The observation has no free-space reading for a volume that has a floor.
    DiskUnread(Volume),
    /// A volume would drop below its floor.
    Disk {
        /// The volume.
        volume: Volume,
        /// The floor, plus unwritten claims and this job's disk on the work volume.
        needed: Mib,
        /// Free space now.
        free: Mib,
    },
}

/// Why a machine cannot take a job: the first admission check it failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Exclusion {
    /// Check 1 failed.
    Incompatible(Incompatibility),
    /// Check 2 failed.
    NotPermitted(NotPermitted),
    /// Check 3 failed: the machine has an open quarantine.
    Quarantined {
        /// The attempt whose failed cleanup opened the quarantine.
        attempt: AttemptId,
        /// Why cleanup failed.
        reason: String,
    },
    /// Check 4 failed: the machine never reported.
    NotObserved,
    /// Check 4 failed: the newest observation is too old.
    Stale {
        /// Its age.
        age: DurationMs,
        /// The stale limit.
        limit: DurationMs,
    },
    /// Check 5 failed.
    Unhealthy(HealthProblem),
    /// Check 6 failed.
    CpuShort {
        /// The job's CPU.
        needed: MilliCores,
        /// CPU free after outside load, the protected share and reservations.
        free: MilliCores,
    },
    /// Check 7 failed.
    MemoryShort {
        /// The job's memory.
        needed: Mib,
        /// Memory free after unused reservations and the protected share.
        free: Mib,
    },
    /// Check 8 failed: the machine names a physical host with no budget.
    UnknownHost(HostId),
    /// Check 8 failed on CPU.
    HostCpuShort {
        /// The physical host.
        host: HostId,
        /// The job's CPU.
        needed: MilliCores,
        /// CPU left in the host's budget.
        free: MilliCores,
    },
    /// Check 8 failed on memory.
    HostMemoryShort {
        /// The physical host.
        host: HostId,
        /// The job's memory.
        needed: Mib,
        /// Memory left in the host's budget.
        free: Mib,
    },
}

impl Exclusion {
    /// The check that failed.
    #[must_use]
    pub fn check(&self) -> Check {
        match self {
            Exclusion::Incompatible(_) => Check::Compatible,
            Exclusion::NotPermitted(_) => Check::Permitted,
            Exclusion::Quarantined { .. } => Check::NotQuarantined,
            Exclusion::NotObserved | Exclusion::Stale { .. } => Check::Fresh,
            Exclusion::Unhealthy(_) => Check::Healthy,
            Exclusion::CpuShort { .. } => Check::CpuFits,
            Exclusion::MemoryShort { .. } => Check::MemoryFits,
            Exclusion::UnknownHost(_) | Exclusion::HostCpuShort { .. } | Exclusion::HostMemoryShort { .. } => {
                Check::HostFits
            }
        }
    }
}

impl fmt::Display for Exclusion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Exclusion::Incompatible(Incompatibility::Os(os)) => write!(f, "The class does not run on {os}."),
            Exclusion::Incompatible(Incompatibility::Arch(arch)) => write!(f, "The class does not run on {arch}."),
            Exclusion::Incompatible(Incompatibility::Gpu(kind)) => {
                write!(f, "The class needs a {kind} GPU, and the machine has none.")
            }
            Exclusion::Incompatible(Incompatibility::Capabilities(missing)) => {
                let names: Vec<&str> = missing.iter().map(|capability| capability.0.as_str()).collect();
                write!(f, "The machine lacks {}.", names.join(", "))
            }
            Exclusion::NotPermitted(NotPermitted::Trust { machine, job }) => {
                write!(f, "The machine is {machine}, and the job requires {job}.")
            }
            Exclusion::NotPermitted(NotPermitted::ManualOnly) => {
                f.write_str("The machine is set to manual placement only.")
            }
            Exclusion::NotPermitted(NotPermitted::Class(class)) => {
                write!(f, "The machine does not take the class {class}.")
            }
            Exclusion::NotPermitted(NotPermitted::Project(Some(project))) => {
                write!(f, "The machine does not take the project {project}.")
            }
            Exclusion::NotPermitted(NotPermitted::Project(None)) => {
                f.write_str("The machine is set aside for named projects, and the job has no project.")
            }
            Exclusion::Quarantined { attempt, reason } => {
                write!(
                    f,
                    "The machine is quarantined after failed cleanup of attempt {attempt}: {reason}"
                )
            }
            Exclusion::NotObserved => f.write_str("The machine has not reported an observation."),
            Exclusion::Stale { age, limit } => {
                write!(f, "Its newest observation is {age} old, and the limit is {limit}.")
            }
            Exclusion::Unhealthy(HealthProblem::Load { load, knee }) => {
                write!(f, "Load per core is {load}, at or over its knee of {knee}.")
            }
            Exclusion::Unhealthy(HealthProblem::Swap { used, limit }) => {
                write!(f, "Swap in use is {used}, at or over its limit of {limit}.")
            }
            Exclusion::Unhealthy(HealthProblem::PressureCritical) => f.write_str("Memory pressure is critical."),
            Exclusion::Unhealthy(HealthProblem::DiskUnread(volume)) => {
                write!(f, "The worker did not report free space on {volume}.")
            }
            Exclusion::Unhealthy(HealthProblem::Disk { volume, needed, free }) => {
                write!(f, "{volume} needs {needed} free, and {free} is free.")
            }
            Exclusion::CpuShort { needed, free } => {
                write!(f, "It needs {needed}, and {free} are free after reservations.")
            }
            Exclusion::MemoryShort { needed, free } => {
                write!(f, "It needs {needed} of memory, and {free} is free after reservations.")
            }
            Exclusion::UnknownHost(host) => write!(f, "Its physical host {host} has no budget."),
            Exclusion::HostCpuShort { host, needed, free } => {
                write!(
                    f,
                    "It needs {needed}, and its physical host {host} has {free} left for Fleet."
                )
            }
            Exclusion::HostMemoryShort { host, needed, free } => {
                write!(
                    f,
                    "It needs {needed} of memory, and its physical host {host} has {free} left for Fleet."
                )
            }
        }
    }
}
