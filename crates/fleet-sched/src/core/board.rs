//! The thread broker's board: what the broker recorded, as `GET /v1/threads` returns it.
//!
//! The service reads the stored requests and the clock in one snapshot. [`Board::build`] does the
//! rest, so every rule about states and counts lives here. The board reports records as records.
//! It never guesses from a record's age whether its caller will ask again.
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::threads::{Record, StoredState, ThreadPolicy, Verdict, provider_of};

/// How many requests one read lists, from 1 to [`Limit::MAX`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit(u16);

impl Limit {
    pub const MAX: u16 = 500;
}

impl Default for Limit {
    fn default() -> Self {
        Self(50)
    }
}

impl TryFrom<u32> for Limit {
    type Error = &'static str;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        u16::try_from(value)
            .ok()
            .filter(|n| (1..=Self::MAX).contains(n))
            .map(Self)
            .ok_or("Ask for 1 to 500 requests.")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    /// The broker's clock, read inside the snapshot the records come from, in Unix milliseconds.
    /// A record's age is `now_ms - decided_ms`. A record dated after `now_ms` has no age.
    pub now_ms: u64,
    /// Positive skew of the stored clock high-water mark ahead of the host wall clock, in
    /// milliseconds (`high_water_ms.saturating_sub(wall_now_ms)`). Zero when in sync.
    #[serde(default)]
    pub clock_skew_ms: u64,
    pub policy: ThreadPolicy,
    /// Every key that holds a slot, with the environment it holds.
    pub holds: BTreeMap<String, String>,
    /// Active holds across all environments and the configured limit, if any, per provider.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<BoardProvider>,
    /// Counts over every stored request, whatever the limit.
    pub totals: Totals,
    /// The newest decisions first, at most the limit.
    pub requests: Vec<BoardRequest>,
}

/// Active holds and configured limit for one provider across all environments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardProvider {
    pub provider: String,
    pub limit: Option<u32>,
    pub holds: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub requests: u32,
    pub waiting: u32,
    pub held: u32,
    #[serde(default)]
    pub expired: u32,
    pub finished: u32,
    pub withdrawn: u32,
    pub ran_locally: u32,
    /// Requests decided after `now_ms`, as when the broker's clock stepped back.
    pub future_dated: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardRequest {
    pub key: String,
    pub project: String,
    pub model: String,
    pub state: RequestState,
    /// The environment the broker granted, whether the key still holds it or not. For a key in
    /// `ran_locally`, the caller's own environment, which holds nothing.
    pub environment: Option<String>,
    /// The time of the last decision the broker recorded for this key, in Unix milliseconds. A
    /// refused request records nothing. A key that holds a slot keeps the decision that granted it.
    pub decided_ms: u64,
    /// Every environment's verdict in that decision, exactly as stored, by environment ID.
    pub verdicts: BTreeMap<String, Verdict>,
}

/// Where a stored request stands: the answer `status` gives for its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    /// The broker's last decision for the key was to wait. Whether the caller asks again is
    /// unknown to the broker.
    Waiting,
    Held,
    /// The hold elapsed past `hold_ttl_ms` with no child reported. It holds no capacity.
    Expired,
    Finished,
    Withdrawn,
    /// The broker left the request to the caller's own machine and holds nothing for it. Whether a
    /// child started there is unknown to the broker.
    RanLocally,
}

/// One stored request: its record and its last decision.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub key: String,
    pub record: Record,
    pub decided_ms: u64,
    pub verdicts: BTreeMap<String, Verdict>,
}

impl Board {
    pub(crate) fn build(
        policy: ThreadPolicy,
        now_ms: u64,
        clock_skew_ms: u64,
        stored: Vec<Stored>,
        limit: Limit,
    ) -> Self {
        let mut totals = Totals::default();
        let mut holds = BTreeMap::new();
        let mut provider_holds: BTreeMap<String, u32> = BTreeMap::new();
        let mut requests: Vec<BoardRequest> = stored
            .into_iter()
            .map(|s| {
                let bump = |n: &mut u32| *n = n.saturating_add(1);
                bump(&mut totals.requests);
                if s.decided_ms > now_ms {
                    bump(&mut totals.future_dated);
                }
                // One match gives each stored state its board state, its count, its environment and
                // any hold. Uses read_state_at(now_ms): durable state for current/pre-lease rows,
                // and original evidence deadline for unmigrated intermediate (`ebd5116`) rows.
                let granted = s.record.environment.clone();
                let (state, environment) = match s.record.read_state_at(now_ms) {
                    StoredState::Waiting => {
                        bump(&mut totals.waiting);
                        (RequestState::Waiting, granted)
                    }
                    StoredState::Held { environment, .. } => {
                        bump(&mut totals.held);
                        holds.insert(s.key.clone(), environment.to_owned());
                        bump(
                            provider_holds
                                .entry(provider_of(&s.record.model).to_owned())
                                .or_default(),
                        );
                        (RequestState::Held, granted)
                    }
                    StoredState::Expired { .. } => {
                        bump(&mut totals.expired);
                        (RequestState::Expired, granted)
                    }
                    StoredState::Finished { .. } => {
                        bump(&mut totals.finished);
                        (RequestState::Finished, granted)
                    }
                    StoredState::Withdrawn => {
                        bump(&mut totals.withdrawn);
                        (RequestState::Withdrawn, granted)
                    }
                    StoredState::RanLocally { environment } => {
                        bump(&mut totals.ran_locally);
                        (RequestState::RanLocally, Some(environment.to_owned()))
                    }
                };
                BoardRequest {
                    key: s.key,
                    project: s.record.project,
                    model: s.record.model,
                    state,
                    environment,
                    decided_ms: s.decided_ms,
                    verdicts: s.verdicts,
                }
            })
            .collect();
        let providers: Vec<BoardProvider> = policy
            .providers
            .keys()
            .chain(provider_holds.keys())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|provider| {
                let limit = policy.providers.get(&provider).copied();
                let holds = provider_holds.get(&provider).copied().unwrap_or_default();
                BoardProvider { provider, limit, holds }
            })
            .collect();
        requests.sort_unstable_by(|a, b| b.decided_ms.cmp(&a.decided_ms).then_with(|| a.key.cmp(&b.key)));
        requests.truncate(usize::from(limit.0));
        Self {
            now_ms,
            clock_skew_ms,
            policy,
            holds,
            providers,
            totals,
            requests,
        }
    }
}

#[cfg(test)]
#[path = "board_props.rs"]
mod props;
