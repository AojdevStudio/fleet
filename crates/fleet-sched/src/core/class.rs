//! Workload classes as data.
//!
//! A later module reads `classes.toml` at the edge and builds a [`ClassTable`]. The core only
//! looks classes up.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::ids::{Capability, ClassName};
use super::job::RetryClass;
use super::machine::{Arch, GpuKind, Os, Scope};
use super::units::{Demand, DurationMs};

/// What a machine must have to run a class.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Needs {
    /// The operating systems the class runs on.
    pub os: Scope<Os>,
    /// The CPU architectures the class runs on.
    pub arch: Scope<Arch>,
    /// The GPU kind the class needs, if any.
    pub gpu: Option<GpuKind>,
    /// The capabilities the class needs. A machine must offer all of them.
    pub capabilities: BTreeSet<Capability>,
}

/// Whether one job of a class may be split across machines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Split {
    /// The job runs whole on one machine.
    Whole,
    /// The job may be split. The prototype still runs it whole.
    MaySplit,
}

/// A command a worker runs to learn whether an attempt still holds a resource outside its
/// process tree, such as a booted simulator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProbeCommand(pub Vec<String>);

/// One workload class.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassSpec {
    /// The demand a job of this class reserves unless it states its own.
    pub demand: Demand,
    /// What a machine must have.
    pub needs: Needs,
    /// The retry class a client gives a job of this class by default.
    pub retry: RetryClass,
    /// The probe that finds resources outside the job's process tree, if any.
    pub probe: Option<ProbeCommand>,
    /// Whether the work may be split.
    pub split: Split,
    /// The run time on the reference machine.
    pub baseline: DurationMs,
}

/// Every class the scheduler knows, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClassTable(pub BTreeMap<ClassName, ClassSpec>);

impl ClassTable {
    /// The class with this name, if there is one.
    #[must_use]
    pub fn get(&self, name: &ClassName) -> Option<&ClassSpec> {
        self.0.get(name)
    }
}
