//! What the app exposes from [`BrokerReads`]: the state, and the board as the broker sent it.
//!
//! Each wire type maps to its exposed type by destructuring every field or matching every
//! variant, with no `..` and no wildcard, so a field or state the broker adds fails to compile here
//! until it is mapped.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use fleet_sched::core::board::{Board, BoardProvider, BoardRequest, RequestState, Totals};
use fleet_sched::core::threads::{Environment, Host, ThreadPolicy, Verdict};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::{BrokerReads, BrokerState};
use crate::model::Timed;

/// The broker as the app holds it. `Current` is the only state with a board the latest read
/// returned. `Failed` carries the last good board, if any, only beside the error and its time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetBroker")]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum BrokerView {
    #[default]
    NotConfigured,
    /// No read has finished yet under the current setting.
    Checking {
        address: String,
    },
    Current {
        address: String,
        read: BoardRead,
    },
    Failed {
        address: String,
        error: String,
        failed_at: DateTime<Utc>,
        /// The newest board a read under this address returned, with its read time.
        last: Option<BoardRead>,
    },
}

impl From<&BrokerReads> for BrokerView {
    fn from(reads: &BrokerReads) -> Self {
        let read = |timed: &Timed<Board>| BoardRead {
            read_at: timed.at,
            board: (&timed.value).into(),
        };
        match reads.state() {
            BrokerState::NotConfigured => Self::NotConfigured,
            BrokerState::Checking(setting) => Self::Checking {
                address: setting.address.to_string(),
            },
            BrokerState::Configured { setting, board } => {
                let address = setting.address.to_string();
                match (board.current(), board.error()) {
                    (Some(current), _) => Self::Current {
                        address,
                        read: read(current),
                    },
                    (None, Some(error)) => Self::Failed {
                        address,
                        error: error.value.clone(),
                        failed_at: error.at,
                        last: board.last_good().map(read),
                    },
                    // No read has recorded anything yet.
                    (None, None) => Self::Checking { address },
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetBoardRead")]
#[serde(rename_all = "camelCase")]
pub struct BoardRead {
    /// When this app finished the read, by its own clock.
    pub read_at: DateTime<Utc>,
    pub board: FleetBoard,
}

/// [`Board`], field for field. Times are the broker's clock in Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetBoard {
    #[ts(type = "number")]
    pub now_ms: u64,
    #[ts(type = "number")]
    pub clock_skew_ms: u64,
    pub policy: FleetThreadPolicy,
    pub holds: BTreeMap<String, String>,
    pub providers: Vec<FleetBoardProvider>,
    pub totals: FleetBoardTotals,
    pub requests: Vec<FleetBoardRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetBoardProvider {
    pub provider: String,
    pub limit: Option<u32>,
    pub holds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetThreadPolicy {
    pub cores_per_thread: u32,
    pub mb_per_thread: u32,
    #[ts(type = "number")]
    pub hold_ttl_ms: u64,
    #[ts(type = "number")]
    pub max_clock_skew_ms: u64,
    pub providers: BTreeMap<String, u32>,
    pub hosts: BTreeMap<String, FleetThreadHost>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetThreadHost {
    pub limit: u32,
    pub environments: BTreeMap<String, FleetThreadEnvironment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetThreadEnvironment {
    pub limit: u32,
    pub protect_cores: u32,
    pub protect_mb: u32,
    pub projects: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetBoardTotals {
    pub requests: u32,
    pub waiting: u32,
    pub held: u32,
    pub expired: u32,
    pub finished: u32,
    pub withdrawn: u32,
    pub ran_locally: u32,
    pub future_dated: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct FleetBoardRequest {
    pub key: String,
    pub project: String,
    pub model: String,
    pub state: FleetRequestState,
    pub environment: Option<String>,
    #[ts(type = "number")]
    pub decided_ms: u64,
    pub verdicts: BTreeMap<String, FleetVerdict>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub enum FleetRequestState {
    Waiting,
    Held,
    Expired,
    Finished,
    Withdrawn,
    RanLocally,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum FleetVerdict {
    Free { slots: u32 },
    Disabled,
    Restricted,
    Missing,
    Stale,
    Pressure,
    NoProject,
    NoModel,
    ProviderLimit,
    HostFull,
    Busy,
    Cpu,
    Memory,
}

impl From<&Board> for FleetBoard {
    fn from(board: &Board) -> Self {
        let Board {
            now_ms,
            clock_skew_ms,
            policy,
            holds,
            providers,
            totals,
            requests,
        } = board;
        Self {
            now_ms: *now_ms,
            clock_skew_ms: *clock_skew_ms,
            policy: policy.into(),
            holds: holds.clone(),
            providers: providers.iter().map(Into::into).collect(),
            totals: totals.into(),
            requests: requests.iter().map(Into::into).collect(),
        }
    }
}

impl From<&BoardProvider> for FleetBoardProvider {
    fn from(entry: &BoardProvider) -> Self {
        let BoardProvider { provider, limit, holds } = entry;
        Self {
            provider: provider.clone(),
            limit: *limit,
            holds: *holds,
        }
    }
}

impl From<&ThreadPolicy> for FleetThreadPolicy {
    fn from(policy: &ThreadPolicy) -> Self {
        let ThreadPolicy {
            cores_per_thread,
            mb_per_thread,
            hold_ttl_ms,
            max_clock_skew_ms,
            providers,
            hosts,
        } = policy;
        Self {
            cores_per_thread: cores_per_thread.get(),
            mb_per_thread: mb_per_thread.get(),
            hold_ttl_ms: hold_ttl_ms.get(),
            max_clock_skew_ms: max_clock_skew_ms.get(),
            providers: providers.clone(),
            hosts: hosts.iter().map(|(id, host)| (id.clone(), host.into())).collect(),
        }
    }
}

impl From<&Host> for FleetThreadHost {
    fn from(host: &Host) -> Self {
        let Host { limit, environments } = host;
        Self {
            limit: *limit,
            environments: environments
                .iter()
                .map(|(id, environment)| (id.clone(), environment.into()))
                .collect(),
        }
    }
}

impl From<&Environment> for FleetThreadEnvironment {
    fn from(environment: &Environment) -> Self {
        let Environment {
            limit,
            protect_cores,
            protect_mb,
            projects,
        } = environment;
        Self {
            limit: *limit,
            protect_cores: *protect_cores,
            protect_mb: *protect_mb,
            projects: projects.iter().cloned().collect(),
        }
    }
}

impl From<&Totals> for FleetBoardTotals {
    fn from(totals: &Totals) -> Self {
        let Totals {
            requests,
            waiting,
            held,
            expired,
            finished,
            withdrawn,
            ran_locally,
            future_dated,
        } = *totals;
        Self {
            requests,
            waiting,
            held,
            expired,
            finished,
            withdrawn,
            ran_locally,
            future_dated,
        }
    }
}

impl From<&BoardRequest> for FleetBoardRequest {
    fn from(request: &BoardRequest) -> Self {
        let BoardRequest {
            key,
            project,
            model,
            state,
            environment,
            decided_ms,
            verdicts,
        } = request;
        Self {
            key: key.clone(),
            project: project.clone(),
            model: model.clone(),
            state: match state {
                RequestState::Waiting => FleetRequestState::Waiting,
                RequestState::Held => FleetRequestState::Held,
                RequestState::Expired => FleetRequestState::Expired,
                RequestState::Finished => FleetRequestState::Finished,
                RequestState::Withdrawn => FleetRequestState::Withdrawn,
                RequestState::RanLocally => FleetRequestState::RanLocally,
            },
            environment: environment.clone(),
            decided_ms: *decided_ms,
            verdicts: verdicts
                .iter()
                .map(|(id, verdict)| (id.clone(), verdict.into()))
                .collect(),
        }
    }
}

impl From<&Verdict> for FleetVerdict {
    fn from(verdict: &Verdict) -> Self {
        match *verdict {
            Verdict::Free(slots) => Self::Free { slots },
            Verdict::Disabled => Self::Disabled,
            Verdict::Restricted => Self::Restricted,
            Verdict::Missing => Self::Missing,
            Verdict::Stale => Self::Stale,
            Verdict::Pressure => Self::Pressure,
            Verdict::NoProject => Self::NoProject,
            Verdict::NoModel => Self::NoModel,
            Verdict::ProviderLimit => Self::ProviderLimit,
            Verdict::HostFull => Self::HostFull,
            Verdict::Busy => Self::Busy,
            Verdict::Cpu => Self::Cpu,
            Verdict::Memory => Self::Memory,
        }
    }
}
