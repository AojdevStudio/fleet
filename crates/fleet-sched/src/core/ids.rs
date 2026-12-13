//! Names and ids.
//!
//! Each kind of name has its own type, so a project name can never stand in for a class name.
//! The edge that reads a name from a file or a request checks its form. The core compares names
//! and never parses them.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

macro_rules! name {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }
    };
}

name!(
    /// A machine that can run work, as named in the inventory.
    MachineId
);
name!(
    /// A physical computer that runs one or more machines as VMs.
    HostId
);
name!(
    /// A workload class, such as `rust-build` or `ios-simulator`.
    ClassName
);
name!(
    /// A project a job belongs to.
    ProjectName
);
name!(
    /// A capability a machine offers, such as `xcode` or `docker`.
    Capability
);
name!(
    /// A disk volume as the worker names it, such as `/` or `/Volumes/Build`.
    Volume
);
name!(
    /// The client's key for one submission. A second submit with the same key gets the same job.
    IdempotencyKey
);
name!(
    /// The person or agent that submitted a job.
    Principal
);
name!(
    /// A Git remote URL.
    RepoUrl
);
name!(
    /// A Git commit hash.
    CommitHash
);
name!(
    /// A Git tree hash.
    TreeHash
);

/// The scheduler's number for an accepted job. It is unique for the life of the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(pub u64);

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A number that goes up with each attempt of a job. A result with an old fence is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fence(pub u64);

impl Fence {
    /// The fence of the next attempt.
    #[must_use]
    pub fn next(self) -> Fence {
        Fence(self.0.saturating_add(1))
    }
}

impl fmt::Display for Fence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// One attempt of a job.
///
/// It is written `<job>.<fence>`, the same text the worker puts in `FLEET_ATTEMPT`. It is a
/// string in JSON, so it can be a map key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct AttemptId {
    /// The job.
    pub job: JobId,
    /// The attempt's fence.
    pub fence: Fence,
}

impl fmt::Display for AttemptId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.job, self.fence)
    }
}

impl From<AttemptId> for String {
    fn from(value: AttemptId) -> Self {
        value.to_string()
    }
}

/// The text was not an attempt id of the form `<job>.<fence>`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("\"{0}\" is not an attempt id. An attempt id is two whole numbers joined by a dot, such as 12.3.")]
pub struct AttemptIdError(String);

impl FromStr for AttemptId {
    type Err = AttemptIdError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || AttemptIdError(text.to_owned());
        let (job, fence) = text.split_once('.').ok_or_else(invalid)?;
        Ok(AttemptId {
            job: JobId(job.parse().map_err(|_| invalid())?),
            fence: Fence(fence.parse().map_err(|_| invalid())?),
        })
    }
}

impl TryFrom<String> for AttemptId {
    type Error = AttemptIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}
