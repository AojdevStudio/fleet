//! What a machine is (its spec) and what it reports (its observations).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use super::ids::{AttemptId, Capability, ClassName, HostId, MachineId, ProjectName, Volume};
use super::units::{BytesPerSec, Demand, LoadPerCore, Mib, MilliCores, SpeedFactor, Timestamp, Usage};

/// An operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Os {
    /// macOS.
    Macos,
    /// Linux.
    Linux,
    /// Windows.
    Windows,
}

/// A CPU architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Arch {
    /// 64-bit ARM.
    Arm64,
    /// 64-bit x86.
    X86_64,
}

impl fmt::Display for Os {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Os::Macos => "macOS",
            Os::Linux => "Linux",
            Os::Windows => "Windows",
        })
    }
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Arch::Arm64 => "arm64",
            Arch::X86_64 => "x86-64",
        })
    }
}

/// A kind of GPU, as a class needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuKind {
    /// An Apple GPU driven through Metal.
    Metal,
    /// An NVIDIA GPU driven through CUDA.
    Cuda,
}

impl fmt::Display for GpuKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            GpuKind::Metal => "Metal",
            GpuKind::Cuda => "CUDA",
        })
    }
}

/// The GPU a machine has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Gpu {
    /// An Apple GPU. With unified memory it shares the machine's memory.
    Metal {
        /// Whether the GPU shares the machine's memory.
        unified_memory: bool,
    },
    /// An NVIDIA GPU with its own memory.
    Cuda {
        /// The GPU's own memory.
        vram: Mib,
    },
}

impl Gpu {
    /// The GPU's kind.
    #[must_use]
    pub fn kind(self) -> GpuKind {
        match self {
            Gpu::Metal { .. } => GpuKind::Metal,
            Gpu::Cuda { .. } => GpuKind::Cuda,
        }
    }
}

/// A set that is either everything or the listed members.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope<T: Ord> {
    /// Every value.
    Any,
    /// Only the listed values.
    Only(BTreeSet<T>),
}

impl<T: Ord> Scope<T> {
    /// Whether the scope includes `value`.
    pub fn includes(&self, value: &T) -> bool {
        match self {
            Scope::Any => true,
            Scope::Only(members) => members.contains(value),
        }
    }
}

/// Which classes and projects may run on a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allowed {
    /// The classes the machine takes.
    pub classes: Scope<ClassName>,
    /// The projects the machine takes. A job with no project runs only where this is `Any`.
    pub projects: Scope<ProjectName>,
}

/// Measured health limits for one machine. A machine past any of them gets no new work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthLimits {
    /// Load per core must stay under this knee.
    pub load_knee: LoadPerCore,
    /// Swap in use must stay under this limit.
    pub swap_limit: Mib,
    /// Each listed volume must keep at least this much free.
    pub disk_floors: BTreeMap<Volume, Mib>,
}

/// Trust boundary for a machine or job. Untrusted work runs only on disposable machines, and
/// trusted work runs only on trusted machines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrustClass {
    /// A trusted machine (holds credentials, standing checkouts, or operator access) or a job
    /// permitted to run there.
    Trusted,
    /// A disposable machine (isolated sandbox) or an untrusted job that must run only there.
    Disposable,
}

impl fmt::Display for TrustClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TrustClass::Trusted => "trusted",
            TrustClass::Disposable => "disposable",
        })
    }
}

/// Whether the scheduler may choose a machine automatically.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlacementMode {
    /// The scheduler may place jobs here automatically.
    #[default]
    Automatic,
    /// The scheduler never chooses this machine automatically.
    Manual,
}

impl fmt::Display for PlacementMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PlacementMode::Automatic => "automatic",
            PlacementMode::Manual => "manual",
        })
    }
}

/// One machine's fixed facts, from the inventory and from benchmarks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineSpec {
    /// The machine.
    pub id: MachineId,
    /// Its operating system.
    pub os: Os,
    /// Its CPU architecture.
    pub arch: Arch,
    /// Its trust class. Required, with no default.
    pub trust: TrustClass,
    /// Whether the scheduler may choose this machine automatically.
    #[serde(default)]
    pub placement: PlacementMode,
    /// Its CPU capacity.
    pub cores: MilliCores,
    /// CPU and memory kept free for services and the operator. Its disk part is unused.
    pub protected: Demand,
    /// Measured health limits.
    pub limits: HealthLimits,
    /// Its GPU, if any.
    pub gpu: Option<Gpu>,
    /// What it offers, such as `xcode` or `docker`.
    pub capabilities: BTreeSet<Capability>,
    /// Which classes and projects may run here.
    pub allowed: Allowed,
    /// The physical computer, when this machine is a VM.
    pub physical_host: Option<HostId>,
    /// Measured speed relative to the reference machine.
    pub speed: SpeedFactor,
    /// Measured link speed from the scheduler's machine, for source transfers.
    pub link: BytesPerSec,
    /// The volume where jobs write their checkout and scratch files.
    pub work_volume: Volume,
}

/// The budget of a physical computer that runs several Fleet machines as VMs.
///
/// The reservations of all its Fleet guests together stay within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostBudget {
    /// CPU for all Fleet guests together.
    pub cpu: MilliCores,
    /// Memory for all Fleet guests together.
    pub memory: Mib,
}

/// The kernel's memory pressure level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pressure {
    /// No pressure.
    Normal,
    /// Some pressure.
    Warning,
    /// Critical pressure.
    Critical,
}

impl fmt::Display for Pressure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Pressure::Normal => "normal",
            Pressure::Warning => "warning",
            Pressure::Critical => "critical",
        })
    }
}

/// One reading of a machine's live state, as its worker reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    /// The one-minute load average divided by the core count.
    pub load_per_core: LoadPerCore,
    /// Busy CPU, from the CPU counters since the last reading.
    pub busy: MilliCores,
    /// Total memory, read live because a VM's memory can shrink.
    pub memory_total: Mib,
    /// Memory available now.
    pub memory_available: Mib,
    /// Swap in use.
    pub swap_used: Mib,
    /// The kernel's memory pressure level.
    pub pressure: Pressure,
    /// Free space per volume. A volume missing here was not read.
    pub disk_free: BTreeMap<Volume, Mib>,
    /// Measured use of this machine's tagged Fleet processes.
    pub fleet_usage: Usage,
    /// Attempts the worker still finds something of, by tag or by class probe.
    pub live: BTreeSet<AttemptId>,
}

/// A value with the scheduler time at which it arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamped<T> {
    /// When the scheduler received the value.
    pub at: Timestamp,
    /// The value.
    pub value: T,
}
