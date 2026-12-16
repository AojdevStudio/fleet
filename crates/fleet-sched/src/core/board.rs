//! The thread broker's board: what the broker recorded, as `GET /v1/threads` returns it.
//!
//! The service reads the stored requests and the clock in one snapshot. [`Board::build`] does the
//! rest, so every rule about states, ages and counts lives here.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::threads::{Record, ThreadPolicy, Verdict};

/// A waiting request that has not asked for this long has stopped asking. The patched T3 waits at
/// most 5 seconds between asks, plus the time it takes to read the machines, so a minute of
/// silence means it gave up.
pub const ASKING_MS: u64 = 60_000;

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
    /// Measure every age from it, never from the reader's own clock.
    pub now_ms: u64,
    pub policy: ThreadPolicy,
    /// Every key that holds a slot, with the environment it holds.
    pub holds: BTreeMap<String, String>,
    /// Counts over every stored request, whatever the limit.
    pub totals: Totals,
    /// The newest decisions first, at most the limit.
    pub requests: Vec<BoardRequest>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub requests: u32,
    pub held: u32,
    pub waiting: u32,
    pub stopped_asking: u32,
    /// Requests decided after `now_ms`, as when the broker's clock stepped back. They have no age.
    pub future_dated: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardRequest {
    pub key: String,
    pub project: String,
    pub model: String,
    pub state: RequestState,
    /// The environment the broker granted, whether the key still holds it or not.
    pub environment: Option<String>,
    /// When the broker last decided for this key, in Unix milliseconds. For a waiting key every
    /// new ask is a new decision. A key that holds a slot keeps the decision that granted it.
    pub decided_ms: u64,
    /// Every environment's verdict in that decision, exactly as stored, by environment ID.
    pub verdicts: BTreeMap<String, Verdict>,
}

/// Where a stored request stands at `now_ms`. Clients show it as is and derive nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    /// No slot yet, and asked again within [`ASKING_MS`].
    Waiting,
    /// No slot, and silent for [`ASKING_MS`] or longer.
    StoppedAsking,
    /// No slot, and decided after `now_ms`, so its age is unknown.
    AgeUnknown,
    Held,
    Finished,
    Withdrawn,
}

/// One stored request: its record and its last decision.
#[derive(Debug, Clone)]
pub(crate) struct Stored {
    pub key: String,
    pub record: Record,
    pub decided_ms: u64,
    pub verdicts: BTreeMap<String, Verdict>,
}

impl Stored {
    /// The answer `status` gives, with a waiting request split by its age.
    fn state(&self, now_ms: u64) -> RequestState {
        let r = &self.record;
        match (r.withdrawn, &r.environment, &r.child) {
            (true, _, _) => RequestState::Withdrawn,
            (false, Some(_), Some(_)) => RequestState::Finished,
            (false, Some(_), None) => RequestState::Held,
            (false, None, _) => match now_ms.checked_sub(self.decided_ms) {
                None => RequestState::AgeUnknown,
                Some(age) if age < ASKING_MS => RequestState::Waiting,
                Some(_) => RequestState::StoppedAsking,
            },
        }
    }
}

impl Board {
    pub(crate) fn build(policy: ThreadPolicy, now_ms: u64, stored: Vec<Stored>, limit: Limit) -> Self {
        let mut totals = Totals::default();
        let mut holds = BTreeMap::new();
        let mut requests: Vec<BoardRequest> = stored
            .into_iter()
            .map(|s| {
                let state = s.state(now_ms);
                let bump = |n: &mut u32| *n = n.saturating_add(1);
                bump(&mut totals.requests);
                if s.decided_ms > now_ms {
                    bump(&mut totals.future_dated);
                }
                match state {
                    RequestState::Held => bump(&mut totals.held),
                    RequestState::Waiting => bump(&mut totals.waiting),
                    RequestState::StoppedAsking => bump(&mut totals.stopped_asking),
                    RequestState::AgeUnknown | RequestState::Finished | RequestState::Withdrawn => {}
                }
                if let (RequestState::Held, Some(environment)) = (state, &s.record.environment) {
                    holds.insert(s.key.clone(), environment.clone());
                }
                BoardRequest {
                    key: s.key,
                    project: s.record.project,
                    model: s.record.model,
                    state,
                    environment: s.record.environment,
                    decided_ms: s.decided_ms,
                    verdicts: s.verdicts,
                }
            })
            .collect();
        requests.sort_unstable_by(|a, b| b.decided_ms.cmp(&a.decided_ms).then_with(|| a.key.cmp(&b.key)));
        requests.truncate(usize::from(limit.0));
        Self {
            now_ms,
            policy,
            holds,
            totals,
            requests,
        }
    }
}

#[cfg(test)]
#[path = "board_props.rs"]
mod props;
