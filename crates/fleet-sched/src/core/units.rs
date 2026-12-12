//! Whole-number units for time, CPU, memory, disk and speed.
//!
//! Every quantity is an integer, so equal inputs give equal outputs on every machine and a value
//! survives a JSON round trip exactly.

use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
use std::ops::{Add, Sub};

use serde::{Deserialize, Serialize};

/// A moment on the scheduler's wall clock, in milliseconds since the Unix epoch.
///
/// The scheduler stamps every event when it arrives. Machine clocks are never compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(pub u64);

impl Timestamp {
    /// The time from `earlier` to `self`, or zero when `earlier` is later.
    #[must_use]
    pub fn since(self, earlier: Timestamp) -> DurationMs {
        DurationMs(self.0.saturating_sub(earlier.0))
    }
}

impl Add<DurationMs> for Timestamp {
    type Output = Timestamp;

    fn add(self, rhs: DurationMs) -> Timestamp {
        Timestamp(self.0.saturating_add(rhs.0))
    }
}

/// A length of time in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DurationMs(pub u64);

impl fmt::Display for DurationMs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ms", self.0)
    }
}

/// A length of time in milliseconds that is never zero, for values the logic divides by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Interval(pub NonZeroU64);

/// CPU in thousandths of a core. One core is `MilliCores(1000)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MilliCores(pub u64);

impl Add for MilliCores {
    type Output = MilliCores;

    fn add(self, rhs: MilliCores) -> MilliCores {
        MilliCores(self.0.saturating_add(rhs.0))
    }
}

impl Sub for MilliCores {
    type Output = MilliCores;

    /// Saturates at zero.
    fn sub(self, rhs: MilliCores) -> MilliCores {
        MilliCores(self.0.saturating_sub(rhs.0))
    }
}

impl fmt::Display for MilliCores {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:03} cores", self.0 / 1000, self.0 % 1000)
    }
}

/// Memory or disk in mebibytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Mib(pub u64);

impl Add for Mib {
    type Output = Mib;

    fn add(self, rhs: Mib) -> Mib {
        Mib(self.0.saturating_add(rhs.0))
    }
}

impl Sub for Mib {
    type Output = Mib;

    /// Saturates at zero.
    fn sub(self, rhs: Mib) -> Mib {
        Mib(self.0.saturating_sub(rhs.0))
    }
}

impl fmt::Display for Mib {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} MiB", self.0)
    }
}

/// A byte count, for source transfers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Bytes(pub u64);

/// A measured link speed in bytes per second. It is never zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BytesPerSec(pub NonZeroU64);

/// The one-minute load average divided by the core count, in thousandths.
///
/// A load of 2.8 per core is `LoadPerCore(2800)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LoadPerCore(pub u32);

impl fmt::Display for LoadPerCore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:03}", self.0 / 1000, self.0 % 1000)
    }
}

/// A fraction in thousandths. 20 percent is `Permille(200)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Permille(pub u32);

/// A machine's measured speed relative to the reference machine, in thousandths.
///
/// `SpeedFactor(2000)` runs a class twice as fast as the reference. It is never zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpeedFactor(pub NonZeroU32);

/// What a job holds on a machine: CPU, memory and scratch disk on the work volume.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Demand {
    /// CPU the job keeps busy.
    pub cpu: MilliCores,
    /// Memory the job takes at its peak. On a Mac the GPU uses this memory too.
    pub memory: Mib,
    /// Scratch disk the job writes on the machine's work volume.
    pub disk: Mib,
}

impl Add for Demand {
    type Output = Demand;

    fn add(self, rhs: Demand) -> Demand {
        Demand {
            cpu: self.cpu + rhs.cpu,
            memory: self.memory + rhs.memory,
            disk: self.disk + rhs.disk,
        }
    }
}

/// Measured CPU and memory use of a set of processes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Usage {
    /// Busy CPU.
    pub cpu: MilliCores,
    /// Resident memory.
    pub memory: Mib,
}
