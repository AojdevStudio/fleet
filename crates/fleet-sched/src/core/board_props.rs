//! The board's rules, stated once over any set of stored requests, any clock and any limit.
//! 300 cases each. `PROPTEST_CASES` overrides that for a deeper run.
use std::collections::BTreeMap;
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};

use proptest::prelude::*;
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};

use super::*;
use crate::core::ids::Fence;
use crate::core::threads::{
    Environment, Holds, Host, MAX_HOLD_TTL_MS, MAX_MAX_CLOCK_SKEW_MS, Request, Transition, provider_of,
};

const IDS: [&str; 5] = ["east", "west", "north", "south", "retired"];

fn config() -> ProptestConfig {
    let base = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_some() {
        base
    } else {
        ProptestConfig { cases: 300, ..base }
    }
}

fn id() -> impl Strategy<Value = String> {
    prop::sample::select(&IDS[..]).prop_map(str::to_owned)
}

fn verdict() -> impl Strategy<Value = Verdict> {
    prop_oneof![
        Just(Verdict::Disabled),
        Just(Verdict::Restricted),
        Just(Verdict::Missing),
        Just(Verdict::Stale),
        Just(Verdict::Pressure),
        Just(Verdict::NoProject),
        Just(Verdict::NoModel),
        Just(Verdict::ProviderLimit),
        Just(Verdict::HostFull),
        Just(Verdict::Busy),
        Just(Verdict::Cpu),
        Just(Verdict::Memory),
        any::<u32>().prop_map(Verdict::Free),
    ]
}

/// A policy that names some of [`IDS`], never `retired`, so some stored verdicts outlive it.
fn policy() -> impl Strategy<Value = ThreadPolicy> {
    let environment = (
        any::<u32>(),
        any::<u32>(),
        any::<u32>(),
        prop::collection::btree_set("[a-z]{1,3}/[a-z]{1,3}", 0..3),
    )
        .prop_map(|(limit, protect_cores, protect_mb, projects)| Environment {
            limit,
            protect_cores,
            protect_mb,
            projects,
        });
    let host = (
        any::<u32>(),
        prop::collection::btree_map(
            prop::sample::select(&IDS[..4]).prop_map(str::to_owned),
            environment,
            0..3,
        ),
    )
        .prop_map(|(limit, environments)| Host { limit, environments });
    (
        1..=u32::MAX,
        1..=u32::MAX,
        1..=MAX_HOLD_TTL_MS,
        1..=MAX_MAX_CLOCK_SKEW_MS,
        prop::collection::btree_map("[a-z]{1,4}", any::<u32>(), 0..3),
        prop::collection::btree_map("[a-z]{1,4}", host, 0..3),
    )
        .prop_map(
            |(cores, mb, hold_ttl_ms, max_clock_skew_ms, providers, hosts)| ThreadPolicy {
                cores_per_thread: NonZeroU32::new(cores).unwrap_or(NonZeroU32::MIN),
                mb_per_thread: NonZeroU32::new(mb).unwrap_or(NonZeroU32::MIN),
                hold_ttl_ms: NonZeroU64::new(hold_ttl_ms).unwrap_or(NonZeroU64::MIN),
                max_clock_skew_ms: NonZeroU64::new(max_clock_skew_ms).unwrap_or(NonZeroU64::MIN),
                providers,
                hosts,
            },
        )
}

/// Any record the store could hold, including shapes the broker never writes.
fn record() -> impl Strategy<Value = Record> {
    (
        "[a-z]{1,3}/[a-z]{1,3}",
        "[a-z]{1,3}/[a-z]{1,3}",
        prop::option::of(id()),
        prop::option::of("child-[0-9]{1,2}"),
        any::<bool>(),
        prop::option::of(id()),
        prop::option::of(1u64..10_000u64),
        prop::option::of(1u64..10_000u64),
    )
        .prop_map(
            |(project, model, environment, child, withdrawn, ran_locally, fence, expired_ms)| Record {
                project,
                model,
                environment,
                child,
                withdrawn,
                ran_locally,
                granted_ms: None,
                expires_at_ms: None,
                intermediate_expires_at_ms: None,
                fence: fence.map(Fence),
                expired_ms,
            },
        )
}

/// A clock and stored requests whose decision times sit on both sides of it, ties and the clock
/// itself drawn often. The input order is shuffled.
fn store() -> impl Strategy<Value = (u64, Vec<Stored>)> {
    let offset = prop_oneof![Just(0), Just(1), 0..1_000_000u64];
    let entry = (
        record(),
        offset,
        any::<bool>(),
        any::<bool>(),
        prop::collection::btree_map(id(), verdict(), 0..4),
    );
    (
        1_000_000..u64::MAX / 2,
        prop::collection::btree_map("[a-z]{1,4}", entry, 0..40),
    )
        .prop_flat_map(|(now, entries)| {
            let stored: Vec<Stored> = entries
                .into_iter()
                .map(|(key, (mut record, offset, future, has_grant_time, verdicts))| {
                    let decided_ms = if future { now + offset } else { now - offset };
                    record.granted_ms = has_grant_time.then_some(decided_ms);
                    record.expires_at_ms = has_grant_time.then_some(decided_ms.saturating_add(1_000));
                    Stored {
                        key,
                        record,
                        decided_ms,
                        verdicts,
                    }
                })
                .collect();
            (Just(now), Just(stored).prop_shuffle())
        })
}

fn limit() -> impl Strategy<Value = Limit> {
    (1u32..=50).prop_map(|n| Limit::try_from(n).unwrap_or_default())
}

/// The state the rules give, written out from the record's durable columns without [`Record::durable_state`].
fn expected(r: &Record) -> RequestState {
    if r.withdrawn {
        RequestState::Withdrawn
    } else if r.ran_locally.is_some() {
        RequestState::RanLocally
    } else if r.environment.is_some() && r.child.is_some() {
        RequestState::Finished
    } else if r.environment.is_some() {
        if r.expired_ms.is_some() {
            RequestState::Expired
        } else {
            RequestState::Held
        }
    } else {
        RequestState::Waiting
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The keys of a JSON object in the order they were written.
struct KeyOrder(Vec<String>);

impl<'de> serde::Deserialize<'de> for KeyOrder {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> Visitor<'de> for Keys {
            type Value = KeyOrder;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<KeyOrder, A::Error> {
                let mut keys = Vec::new();
                while let Some((key, IgnoredAny)) = map.next_entry::<String, IgnoredAny>()? {
                    keys.push(key);
                }
                Ok(KeyOrder(keys))
            }
        }
        deserializer.deserialize_map(Keys)
    }
}

proptest! {
    #![proptest_config(config())]

    /// The totals count every stored request by its stored state, and every request dated after
    /// the clock, whatever the page.
    #[test]
    fn totals_count_every_request_by_its_state(policy in policy(), (now, stored) in store(), limit in limit()) {
        let states: Vec<RequestState> = stored.iter().map(|s| expected(&s.record)).collect();
        let of = |state: RequestState| count(states.iter().filter(|s| **s == state).count());
        let holds: BTreeMap<String, String> = stored
            .iter()
            .zip(&states)
            .filter(|(_, state)| **state == RequestState::Held)
            .filter_map(|(s, _)| Some((s.key.clone(), s.record.environment.clone()?)))
            .collect();
        let future = count(stored.iter().filter(|s| s.decided_ms > now).count());
        let mut expected_provider_holds: BTreeMap<String, u32> = BTreeMap::new();
        for (s, state) in stored.iter().zip(&states) {
            if *state == RequestState::Held {
                let entry = expected_provider_holds
                    .entry(provider_of(&s.record.model).to_owned())
                    .or_default();
                *entry = entry.saturating_add(1);
            }
        }
        let expected_providers: Vec<BoardProvider> = policy
            .providers
            .keys()
            .chain(expected_provider_holds.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|provider| BoardProvider {
                limit: policy.providers.get(&provider).copied(),
                holds: expected_provider_holds.get(&provider).copied().unwrap_or_default(),
                provider,
            })
            .collect();
        let board = Board::build(policy, now, 0, stored.clone(), limit);
        prop_assert_eq!(board.totals, Totals {
            requests: count(stored.len()),
            waiting: of(RequestState::Waiting),
            held: of(RequestState::Held),
            expired: of(RequestState::Expired),
            finished: of(RequestState::Finished),
            withdrawn: of(RequestState::Withdrawn),
            ran_locally: of(RequestState::RanLocally),
            future_dated: future,
        });
        prop_assert_eq!(board.holds, holds);
        prop_assert_eq!(board.providers, expected_providers);
        for request in &board.requests {
            let Some(s) = stored.iter().find(|s| s.key == request.key) else {
                return Err(TestCaseError::fail(format!("{} was never stored", request.key)));
            };
            prop_assert_eq!(request.state, expected(&s.record), "{}", request.key);
        }
    }

    /// The page is the newest `limit` requests, newest first, ties by key.
    #[test]
    fn the_page_is_the_newest_requests_in_order(policy in policy(), (now, stored) in store(), limit in limit()) {
        let mut order: Vec<(u64, String)> = stored.iter().map(|s| (s.decided_ms, s.key.clone())).collect();
        order.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        order.truncate(usize::from(limit.0));
        let board = Board::build(policy, now, 0, stored, limit);
        let page: Vec<(u64, String)> = board.requests.iter().map(|r| (r.decided_ms, r.key.clone())).collect();
        prop_assert_eq!(page, order);
    }

    /// A board survives JSON both ways unchanged.
    #[test]
    fn a_board_round_trips_through_json(policy in policy(), (now, stored) in store(), limit in limit()) {
        let board = Board::build(policy, now, 0, stored, limit);
        let text = serde_json::to_string(&board).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let back: Board = serde_json::from_str(&text).map_err(|e| TestCaseError::fail(format!("{e} in {text}")))?;
        prop_assert_eq!(back, board);
    }

    /// Each listed request keeps the verdicts stored at its decision, even for environments the
    /// policy no longer names, written in environment ID order.
    #[test]
    fn verdicts_are_the_stored_ones_in_environment_order(policy in policy(), (now, stored) in store(), limit in limit()) {
        let board = Board::build(policy, now, 0, stored.clone(), limit);
        for request in &board.requests {
            let Some(s) = stored.iter().find(|s| s.key == request.key) else {
                return Err(TestCaseError::fail(format!("{} was never stored", request.key)));
            };
            prop_assert_eq!(&request.verdicts, &s.verdicts, "{}", request.key);
            let text = serde_json::to_string(&request.verdicts).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let KeyOrder(written) = serde_json::from_str(&text).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let sorted: Vec<String> = s.verdicts.keys().cloned().collect();
            prop_assert_eq!(written, sorted, "{}", text);
        }
    }

    /// The board's state and environment for every key are the ones `status` answers.
    #[test]
    fn the_state_is_what_status_answers(policy in policy(), (now, stored) in store()) {
        let all = Limit::try_from(u32::from(Limit::MAX)).unwrap_or_default();
        let board = Board::build(policy.clone(), now, 0, stored.clone(), all);
        prop_assert_eq!(board.requests.len(), stored.len());
        for s in &stored {
            let status = Request::Status {
                key: s.key.clone(),
                allow_expired: Some(true),
            };
            let transition = policy
                .transition(&status, Some(s.record.clone()), None, &Holds::default(), Fence(0), now, 0, 0)
                .map_err(TestCaseError::fail)?;
            let Transition::Read(reply) = transition else {
                return Err(TestCaseError::fail(format!("status changed {}", s.key)));
            };
            let answer = serde_json::to_value(&reply).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let Some(shown) = board.requests.iter().find(|r| r.key == s.key) else {
                return Err(TestCaseError::fail(format!("{} is not on the board", s.key)));
            };
            let state = serde_json::to_value(shown.state).map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(&answer["state"], &state, "{}", s.key);
            if let Some(environment) = answer.get("environment") {
                prop_assert_eq!(environment.as_str(), shown.environment.as_deref(), "{}", s.key);
            }
        }
    }

    /// A limit is accepted exactly from 1 to 500.
    #[test]
    fn a_limit_is_1_to_500(n in prop_oneof![0u32..=600, any::<u32>()]) {
        prop_assert_eq!(Limit::try_from(n).is_ok(), (1..=500).contains(&n));
    }
}
