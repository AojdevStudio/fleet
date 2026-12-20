//! The `local` field's rules, stated once over any samples, any holds and any stored record.
//! 300 cases each. `PROPTEST_CASES` overrides that for a deeper run.
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;
use crate::core::ids::Fence;

const IDS: [&str; 3] = ["east", "west", "north"];
/// The policy's environments and one it does not name, as a caller's own machine can be.
const LOCALS: [&str; 4] = ["east", "west", "north", "laptop"];

fn config() -> ProptestConfig {
    let base = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_some() {
        base
    } else {
        ProptestConfig { cases: 300, ..base }
    }
}

fn policy() -> ThreadPolicy {
    toml::from_str(
        r#"
        cores_per_thread = 1
        mb_per_thread = 1000
        [hosts.rack]
        limit = 3
        [hosts.rack.environments.east]
        limit = 2
        protect_cores = 0
        protect_mb = 0
        projects = ["repo"]
        [hosts.rack.environments.west]
        limit = 2
        protect_cores = 1
        protect_mb = 500
        projects = ["repo"]
        [hosts.desk]
        limit = 2
        [hosts.desk.environments.north]
        limit = 2
        protect_cores = 0
        protect_mb = 0
        projects = ["repo", "other"]
        "#,
    )
    .unwrap_or_else(|e| panic!("the test policy is valid: {e}"))
}

const NOW: u64 = 1_000;
const STALE_MS: u64 = 50;

fn sample() -> impl Strategy<Value = Sample> {
    (
        prop_oneof![4 => (NOW - 40)..=NOW, 1 => (NOW - 60)..(NOW + 5)],
        0u32..3,
        1u32..9,
        prop_oneof![4 => 0u32..50, 1 => 0u32..102],
        prop_oneof![4 => 2000u32..6000, 1 => 0u32..2000],
        prop::bool::weighted(0.9),
        prop::bool::weighted(0.9),
        prop::bool::weighted(0.9),
    )
        .prop_map(
            |(at_ms, active, cpu_count, cpu_used_percent, available_mb, healthy, project, model)| Sample {
                at_ms,
                active,
                cpu_count,
                cpu_used_percent,
                available_mb,
                healthy,
                projects: if project {
                    BTreeMap::from([("repo".into(), "p".into()), ("other".into(), "q".into())])
                } else {
                    BTreeMap::new()
                },
                models: if model {
                    BTreeSet::from(["provider/model".into()])
                } else {
                    BTreeSet::new()
                },
            },
        )
}

fn samples() -> impl Strategy<Value = BTreeMap<String, Sample>> {
    prop::collection::btree_map(prop::sample::select(&IDS[..]).prop_map(str::to_owned), sample(), 1..4)
}

fn held() -> impl Strategy<Value = BTreeMap<String, u32>> {
    let count = prop_oneof![3 => Just(0u32), 1 => 1u32..3];
    prop::collection::btree_map(prop::sample::select(&IDS[..]).prop_map(str::to_owned), count, 0..4)
}

fn local() -> impl Strategy<Value = String> {
    prop::sample::select(&LOCALS[..]).prop_map(str::to_owned)
}

/// Any record the store could hold for key `k`, including shapes the broker never writes.
fn record(ran_locally: impl Strategy<Value = Option<String>>) -> impl Strategy<Value = Record> {
    (
        prop::sample::select(&["repo", "other"][..]),
        prop::sample::select(&["provider/model", "provider/else"][..]),
        prop::option::of(prop::sample::select(&IDS[..])),
        prop::option::of(prop::sample::select(&["child-1", "child-2"][..])),
        prop::bool::weighted(0.2),
        ran_locally,
    )
        .prop_map(|(project, model, environment, child, withdrawn, ran_locally)| Record {
            project: project.into(),
            model: model.into(),
            environment: environment.map(Into::into),
            child: child.map(Into::into),
            withdrawn,
            ran_locally,
            granted_ms: None,
            fence: None,
        })
}

/// A stored record that is sometimes left to its caller.
fn any_record() -> impl Strategy<Value = Option<Record>> {
    prop::option::weighted(0.5, record(prop::option::weighted(0.2, local())))
}

/// A record with no new state, as origin/main could have written it.
fn main_record() -> impl Strategy<Value = Option<Record>> {
    prop::option::of(record(Just(None)))
}

/// Any request on key `k`, well formed or not, carrying `local` as given.
fn request(local: impl Strategy<Value = Option<String>>) -> impl Strategy<Value = Request> {
    let key = prop_oneof![4 => Just("k".to_owned()), 1 => Just(" k".to_owned()), 1 => Just(String::new())];
    prop_oneof![
        4 => (
            key.clone(),
            prop::sample::select(&["repo", "other"][..]),
            prop::sample::select(&["provider/model", "provider/else", "nomodel"][..]),
            samples(),
            local,
        )
            .prop_map(|(key, project, model, samples, local)| Request::Reserve {
                key,
                project: project.into(),
                model: model.into(),
                samples,
                local,
            }),
        1 => (key.clone(), prop::sample::select(&["child-1", "child-2", " child-1"][..]))
            .prop_map(|(key, child)| Request::Finish { key, child: child.into(), fence: None }),
        1 => (key.clone(), prop::sample::select(&LOCALS[..]))
            .prop_map(|(key, environment)| Request::NotStarted { key, environment: environment.into(), fence: None }),
        1 => key.prop_map(|key| Request::Status { key }),
    ]
}

fn reserve(record: Option<&Record>, samples: BTreeMap<String, Sample>, local: Option<String>) -> Request {
    Request::Reserve {
        key: "k".into(),
        project: record.map_or("repo", |r| &r.project).into(),
        model: record.map_or("provider/model", |r| &r.model).into(),
        samples,
        local,
    }
}

/// What a transition does, as comparable JSON.
fn summary(result: Result<Transition<'_>, &str>) -> Value {
    match result {
        Err(message) => json!({"refused": message}),
        Ok(Transition::Withdraw) => json!({"withdraw": true}),
        Ok(Transition::Read(reply)) => json!({"read": reply}),
        Ok(Transition::Release { environment, child }) => json!({"release": [environment, child]}),
        Ok(Transition::Save {
            project,
            model,
            decision,
            grant: _,
        }) => json!({"save": {"project": project, "model": model, "decision": decision}}),
        Ok(Transition::Local {
            project,
            model,
            environment,
            decision,
        }) => json!({"local": {"project": project, "model": model, "environment": environment, "decision": decision}}),
    }
}

/// The `state` a caller sees for a transition. A `save` answers `launch` or `waiting` by its target.
fn answer(summary: &Value) -> &str {
    if let Some(save) = summary.get("save") {
        return if save["decision"]["target"].is_null() {
            "waiting"
        } else {
            "launch"
        };
    }
    if summary.get("local").is_some() {
        return "ran_locally";
    }
    summary["read"]["state"].as_str().unwrap_or("changed")
}

/// origin/main's `transition` at 1916708, kept as it was so the new one can be compared to it.
fn main_transition<'a>(
    policy: &ThreadPolicy,
    request: &'a Request,
    record: Option<Record>,
    child_owner: Option<&str>,
    held: &BTreeMap<String, u32>,
) -> Result<Transition<'a>, &'static str> {
    let key = request.key();
    if key.is_empty() || key.trim() != key || key.len() > 200 {
        return Err("Supply a stable request key of 1 to 200 bytes without surrounding whitespace.");
    }
    if let Some(saved) = record {
        if let Request::Reserve { project, model, .. } = request
            && (project != &saved.project || model != &saved.model)
        {
            return Err("This key belongs to a different project or model.");
        }
        if let Request::NotStarted { environment, .. } = request {
            if saved.environment.as_ref() != Some(environment) || saved.child.is_some() {
                return Err("Only the assigned machine can return an unused permit.");
            }
            return Ok(if saved.withdrawn {
                Transition::Read(Reply::Withdrawn)
            } else {
                Transition::Withdraw
            });
        }
        if saved.withdrawn {
            return if matches!(request, Request::Finish { .. }) {
                Err("A withdrawn permit has no child.")
            } else {
                Ok(Transition::Read(Reply::Withdrawn))
            };
        }
        if let Request::Finish { child, .. } = request {
            let environment = saved.environment.ok_or("A waiting request has no child to finish.")?;
            if child.trim() != child
                || child.is_empty()
                || child_owner.is_some_and(|owner| owner != key)
                || saved.child.as_ref().is_some_and(|prior| prior != child)
            {
                return Err("Supply a unique terminal child ID without surrounding whitespace.");
            }
            return Ok(Transition::Release { environment, child });
        }
        if let Some(environment) = saved.environment {
            return Ok(Transition::Read(match saved.child {
                Some(child) => Reply::Finished { environment, child },
                None => Reply::Held {
                    environment,
                    fence: None,
                },
            }));
        }
        if matches!(request, Request::Status { .. }) {
            return Ok(Transition::Read(Reply::Pending));
        }
    }
    let Request::Reserve {
        project,
        model,
        samples,
        ..
    } = request
    else {
        return Err("Unknown thread key.");
    };
    let (provider, slug) = model
        .split_once('/')
        .filter(|(p, s)| !p.is_empty() && !s.is_empty())
        .ok_or("Name the provider and model as provider/model.")?;
    let empty_providers = BTreeMap::new();
    Ok(Transition::Save {
        project,
        model,
        decision: policy.decide(&Inputs {
            project,
            provider,
            model: slug,
            samples,
            held,
            provider_held: &empty_providers,
            now: NOW,
            stale_ms: STALE_MS,
        }),
        grant: None,
    })
}

fn run(request: &Request, record: Option<Record>, owner: Option<&str>, held: &BTreeMap<String, u32>) -> Value {
    let holds = Holds {
        environments: held.clone(),
        providers: BTreeMap::new(),
    };
    summary(policy().transition(request, record, owner, &holds, Fence(0), NOW, STALE_MS))
}

proptest! {
    #![proptest_config(config())]

    /// With `local`, a reserve on any key is answered, and never with `waiting`.
    #[test]
    fn a_local_reserve_never_waits(
        record in any_record(),
        samples in samples(), held in held(), local in local(),
    ) {
        let request = reserve(record.as_ref(), samples, Some(local));
        let result = run(&request, record, None, &held);
        prop_assert!(result.get("refused").is_none(), "{}", result);
        prop_assert_ne!(answer(&result), "waiting", "{}", result);
    }

    /// With `local`, a key that would get a new decision answers `launch` exactly when the same
    /// request without `local` is granted another environment, and it is the same grant. Otherwise
    /// it records that same decision and ends in `ran_locally`. A key with an older answer keeps it.
    #[test]
    fn local_launches_exactly_when_the_plain_request_goes_elsewhere(
        record in any_record(),
        samples in samples(), held in held(), local in local(),
    ) {
        let with = run(&reserve(record.as_ref(), samples.clone(), Some(local.clone())), record.clone(), None, &held);
        let without = run(&reserve(record.as_ref(), samples, None), record.clone(), None, &held);
        let fresh = record
            .as_ref()
            .is_none_or(|r| r.state_at(NOW, policy().hold_ttl_ms) == StoredState::Waiting);
        let elsewhere = without["save"]["decision"]["target"]["environmentId"]
            .as_str()
            .is_some_and(|granted| granted != local);
        if fresh && elsewhere {
            prop_assert_eq!(answer(&with), "launch");
            prop_assert_eq!(&with, &without);
        } else if fresh {
            prop_assert_eq!(answer(&with), "ran_locally", "{}", with);
            prop_assert_eq!(&with["local"]["environment"], &json!(local));
            prop_assert_eq!(&with["local"]["decision"], &without["save"]["decision"]);
        } else {
            prop_assert_eq!(&with, &without);
        }
    }

    /// Without `local`, every request on every record origin/main could store gets origin/main's
    /// transition: a valid request the same decision, reply and record to store, and a refused one
    /// the same refusal from the core. A reserve stores the same request JSON. The SQLite write is
    /// checked on loopback in `tests/threads/legacy.rs`. A request serde refuses, such as one with
    /// an unknown field, is outside this property, and its error text may now name `local`.
    #[test]
    fn without_local_a_request_gets_what_main_gives(
        record in main_record(), request in request(Just(None)), held in held(),
        owner in prop::option::of(prop::sample::select(&["k", "other-key"][..])),
    ) {
        let new = run(&request, record.clone(), owner, &held);
        let old = summary(main_transition(&policy(), &request, record, owner, &held));
        prop_assert_eq!(&new, &old);
        if let Request::Reserve { .. } = request {
            let stored = serde_json::to_value(&request).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let fields: Vec<&str> = stored.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
            prop_assert_eq!(fields, ["key", "model", "op", "project", "samples"]);
        }
    }

    /// A key that ran locally is terminal: every later request reads `ran_locally` with the same
    /// environment or is refused, so nothing is ever stored for it again.
    #[test]
    fn a_ran_locally_key_is_terminal(
        record in record(local().prop_map(Some)).prop_map(|r| Record { withdrawn: false, ..r }),
        request in request(prop::option::of(local())), held in held(),
        owner in prop::option::of(prop::sample::select(&["k", "other-key"][..])),
    ) {
        let environment = record.ran_locally.clone();
        let result = run(&request, Some(record), owner, &held);
        let read = json!({"read": {"state": "ran_locally", "environment": environment}});
        prop_assert!(result == read || result.get("refused").is_some(), "{}", result);
        if result.get("refused").is_none() {
            prop_assert!(matches!(request, Request::Reserve { .. } | Request::Status { .. }), "{}", result);
        }
    }

    /// A malformed `local` is refused before anything is read or decided, on any key: an explicit
    /// `null` or a number when the request is parsed, a string of the wrong shape by the core.
    #[test]
    fn a_malformed_local_is_refused(
        record in any_record(), samples in samples(), held in held(),
        local in prop_oneof![
            Just(json!(null)), Just(json!(7)), Just(json!("")), Just(json!(" east")),
            Just(json!("east\n")), Just(json!("x".repeat(201))),
        ],
    ) {
        let mut body = serde_json::to_value(reserve(record.as_ref(), samples, None))
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        body["local"] = local.clone();
        match serde_json::from_value::<Request>(body) {
            Err(_) => prop_assert!(!local.is_string(), "{} was refused as JSON", local),
            Ok(request) => prop_assert_eq!(
                run(&request, record, None, &held),
                json!({"refused": "Name the local environment in 1 to 200 bytes without surrounding whitespace."})
            ),
        }
    }
}

#[derive(Debug, Clone)]
enum CapOp {
    Reserve { key: usize, provider: usize, local: bool },
    Finish { key: usize },
    Withdraw { key: usize },
}

const CAP_PROVIDERS: [&str; 4] = ["alpha", "beta", "zero", "uncapped"];

fn cap_ops() -> impl Strategy<Value = Vec<CapOp>> {
    prop::collection::vec(
        prop_oneof![
            5 => (0..12usize, 0..CAP_PROVIDERS.len(), prop::bool::weighted(0.25))
                .prop_map(|(key, provider, local)| CapOp::Reserve { key, provider, local }),
            2 => (0..12usize).prop_map(|key| CapOp::Finish { key }),
            2 => (0..12usize).prop_map(|key| CapOp::Withdraw { key }),
        ],
        1..60,
    )
}

proptest! {
    #![proptest_config(config())]

    /// Across arbitrary reserve, finish, and withdraw sequences over multiple idle hosts and
    /// environments with abundant machine capacity, active holds for every capped provider never
    /// exceed `policy.providers[provider]`. Completing or withdrawing frees a hold immediately.
    #[test]
    fn provider_caps_never_exceed_configured_limits_across_sequences(
        alpha_limit in 0u32..=4,
        beta_limit in 0u32..=4,
        ops in cap_ops(),
    ) {
        let mut policy: ThreadPolicy = toml::from_str(
            r#"
            cores_per_thread = 1
            mb_per_thread = 1000
            [hosts.rack]
            limit = 16
            [hosts.rack.environments.east]
            limit = 8
            protect_cores = 0
            protect_mb = 0
            projects = ["repo"]
            [hosts.rack.environments.west]
            limit = 8
            protect_cores = 0
            protect_mb = 0
            projects = ["repo"]
            [hosts.desk]
            limit = 16
            [hosts.desk.environments.north]
            limit = 8
            protect_cores = 0
            protect_mb = 0
            projects = ["repo"]
            "#,
        )
        .unwrap_or_else(|e| panic!("valid policy: {e}"));
        policy.providers.insert("alpha".into(), alpha_limit);
        policy.providers.insert("beta".into(), beta_limit);
        policy.providers.insert("zero".into(), 0);

        let all_models: BTreeSet<String> = CAP_PROVIDERS.iter().map(|p| format!("{p}/model")).collect();
        let healthy_sample = Sample {
            at_ms: NOW,
            active: 0,
            cpu_count: 32,
            cpu_used_percent: 0,
            available_mb: 64_000,
            healthy: true,
            projects: BTreeMap::from([("repo".into(), "proj".into())]),
            models: all_models,
        };
        let samples = BTreeMap::from([
            ("east".into(), healthy_sample.clone()),
            ("west".into(), healthy_sample.clone()),
            ("north".into(), healthy_sample),
        ]);

        let mut records: BTreeMap<String, Record> = BTreeMap::new();
        let mut child_seq = 0u32;
        let mut last_fence = Fence(0);

        for op in ops {
            let mut holds = Holds::default();
            for rec in records.values() {
                holds.record_at(rec, NOW, policy.hold_ttl_ms);
            }

            match op {
                CapOp::Reserve { key, provider, local } => {
                    let key_name = format!("k-{key}");
                    let existing = records.get(&key_name).cloned();
                    // Keep model stable for an existing key so we exercise retries on waiting keys.
                    let model = existing
                        .as_ref()
                        .map_or_else(|| format!("{}/model", CAP_PROVIDERS[provider]), |r| r.model.clone());
                    let provider_name = provider_of(&model).to_owned();
                    let was_fresh = existing
                        .as_ref()
                        .is_none_or(|r| r.state_at(NOW, policy.hold_ttl_ms) == StoredState::Waiting);
                    let at_cap = policy.providers.get(&provider_name).is_some_and(|&lim| {
                        holds.providers.get(&provider_name).copied().unwrap_or_default() >= lim
                    });

                    let request = Request::Reserve {
                        key: key_name.clone(),
                        project: "repo".into(),
                        model: model.clone(),
                        samples: samples.clone(),
                        local: local.then(|| "laptop".into()),
                    };
                    let transition = policy
                        .transition(&request, existing, None, &holds, last_fence, NOW, STALE_MS)
                        .map_err(TestCaseError::fail)?;

                    match transition {
                        Transition::Save { decision, grant, .. } => {
                            if was_fresh && at_cap {
                                prop_assert!(decision.target.is_none(), "granted over cap for {}", provider_name);
                                for verdict in decision.verdicts.values() {
                                    prop_assert_eq!(verdict, &Verdict::ProviderLimit);
                                }
                            } else if was_fresh && !local {
                                prop_assert!(
                                    decision.target.is_some(),
                                    "abundant machine slots should grant {}",
                                    provider_name
                                );
                            }
                            if let Some(g) = grant {
                                last_fence = g.fence;
                            }
                            records.insert(
                                key_name,
                                Record {
                                    project: "repo".into(),
                                    model,
                                    environment: decision.target.map(|t| t.environment_id),
                                    child: None,
                                    withdrawn: false,
                                    ran_locally: None,
                                    granted_ms: grant.map(|g| g.granted_ms),
                                    fence: grant.map(|g| g.fence),
                                },
                            );
                        }
                        Transition::Local { environment, decision, .. } => {
                            prop_assert!(local);
                            prop_assert_eq!(decision.target, None);
                            if was_fresh && at_cap {
                                for verdict in decision.verdicts.values() {
                                    prop_assert_eq!(verdict, &Verdict::ProviderLimit);
                                }
                            }
                            records.insert(
                                key_name,
                                Record {
                                    project: "repo".into(),
                                    model,
                                    environment: None,
                                    child: None,
                                    withdrawn: false,
                                    ran_locally: Some(environment.to_owned()),
                                    granted_ms: None,
                                    fence: None,
                                },
                            );
                        }
                        Transition::Read(_) => {}
                        other => return Err(TestCaseError::fail(format!("unexpected reserve transition: {other:?}"))),
                    }
                }
                CapOp::Finish { key } => {
                    let key_name = format!("k-{key}");
                    let Some(existing) = records.get(&key_name).cloned() else {
                        continue;
                    };
                    if !matches!(existing.state_at(NOW, policy.hold_ttl_ms), StoredState::Held { .. }) {
                        continue;
                    }
                    child_seq += 1;
                    let child = format!("child-{child_seq}");
                    let request = Request::Finish {
                        key: key_name.clone(),
                        child: child.clone(),
                        fence: existing.fence,
                    };
                    let transition = policy
                        .transition(&request, Some(existing), None, &holds, last_fence, NOW, STALE_MS)
                        .map_err(TestCaseError::fail)?;
                    let Transition::Release { .. } = transition else {
                        return Err(TestCaseError::fail(format!("expected release, got {transition:?}")));
                    };
                    if let Some(rec) = records.get_mut(&key_name) {
                        rec.child = Some(child);
                    }
                }
                CapOp::Withdraw { key } => {
                    let key_name = format!("k-{key}");
                    let Some(existing) = records.get(&key_name).cloned() else {
                        continue;
                    };
                    let StoredState::Held { environment, fence } = existing.state_at(NOW, policy.hold_ttl_ms) else {
                        continue;
                    };
                    let request = Request::NotStarted {
                        key: key_name.clone(),
                        environment: environment.to_owned(),
                        fence,
                    };
                    let transition = policy
                        .transition(&request, Some(existing), None, &holds, last_fence, NOW, STALE_MS)
                        .map_err(TestCaseError::fail)?;
                    let Transition::Withdraw = transition else {
                        return Err(TestCaseError::fail(format!("expected withdraw, got {transition:?}")));
                    };
                    if let Some(rec) = records.get_mut(&key_name) {
                        rec.withdrawn = true;
                    }
                }
            }

            // Invariant: active holds per provider never exceed the configured cap.
            let mut active_by_provider: BTreeMap<String, u32> = BTreeMap::new();
            for rec in records.values() {
                if matches!(rec.state_at(NOW, policy.hold_ttl_ms), StoredState::Held { .. }) {
                    *active_by_provider
                        .entry(provider_of(&rec.model).to_owned())
                        .or_default() += 1;
                }
            }
            for (provider, &limit) in &policy.providers {
                let held = active_by_provider.get(provider).copied().unwrap_or_default();
                prop_assert!(
                    held <= limit,
                    "provider {} held {} > limit {}",
                    provider,
                    held,
                    limit
                );
            }
            prop_assert_eq!(active_by_provider.get("zero").copied().unwrap_or_default(), 0);
        }
    }
}

#[derive(Debug, Clone)]
enum LeaseOp {
    Reserve { key: usize, local: bool },
    Finish { key: usize, fence_mode: FenceMode },
    NotStarted { key: usize, fence_mode: FenceMode },
    Status { key: usize },
    Advance { delta_ms: u64 },
}

#[derive(Debug, Clone, Copy)]
enum FenceMode {
    Matching,
    Absent,
    StaleZero,
    StalePrevious,
    Future,
}

fn fence_mode() -> impl Strategy<Value = FenceMode> {
    prop_oneof![
        3 => Just(FenceMode::Matching),
        2 => Just(FenceMode::Absent),
        1 => Just(FenceMode::StaleZero),
        2 => Just(FenceMode::StalePrevious),
        1 => Just(FenceMode::Future),
    ]
}

fn lease_ops() -> impl Strategy<Value = Vec<LeaseOp>> {
    prop::collection::vec(
        prop_oneof![
            5 => (0..10usize, prop::bool::weighted(0.2))
                .prop_map(|(key, local)| LeaseOp::Reserve { key, local }),
            3 => (0..10usize, fence_mode())
                .prop_map(|(key, fence_mode)| LeaseOp::Finish { key, fence_mode }),
            2 => (0..10usize, fence_mode())
                .prop_map(|(key, fence_mode)| LeaseOp::NotStarted { key, fence_mode }),
            1 => (0..10usize).prop_map(|key| LeaseOp::Status { key }),
            3 => prop_oneof![Just(0u64), Just(1u64), 10u64..150u64]
                .prop_map(|delta_ms| LeaseOp::Advance { delta_ms }),
        ],
        1..80,
    )
}

fn pick_fence(mode: FenceMode, current: Option<Fence>, last_fence: Fence) -> Option<Fence> {
    match mode {
        FenceMode::Matching => current,
        FenceMode::Absent => None,
        FenceMode::StaleZero => Some(Fence(0)),
        FenceMode::StalePrevious => Some(Fence(current.map_or(0, |f| f.0.saturating_sub(1)))),
        FenceMode::Future => Some(last_fence.next()),
    }
}

proptest! {
    #![proptest_config(config())]

    /// Across arbitrary reserve, finish, withdrawal, status and monotonic clock sequences:
    /// 1. Live holds are counted exactly once per environment, host and provider (never twice,
    ///    never exceeding any configured limit, and expired holds never count).
    /// 2. An expired hold is never revived by any request or later timestamp; reports on it are
    ///    always refused and change nothing.
    /// 3. Every granted hold gets a strictly larger fence than all prior grants, and any report
    ///    carrying a different fence is refused and changes nothing.
    #[test]
    fn hold_expiry_and_fences_preserve_capacity_irreversibility_and_monotonicity(
        hold_ttl_ms in 10u64..=200u64,
        host_limit in 1u32..=3,
        provider_limit in 1u32..=3,
        ops in lease_ops(),
    ) {
        let mut policy: ThreadPolicy = toml::from_str(
            r#"
            cores_per_thread = 1
            mb_per_thread = 1000
            [hosts.rack]
            limit = 2
            [hosts.rack.environments.east]
            limit = 2
            protect_cores = 0
            protect_mb = 0
            projects = ["repo"]
            [hosts.rack.environments.west]
            limit = 2
            protect_cores = 0
            protect_mb = 0
            projects = ["repo"]
            "#,
        )
        .unwrap_or_else(|e| panic!("valid policy: {e}"));
        policy.hold_ttl_ms = NonZeroU64::new(hold_ttl_ms).unwrap_or(NonZeroU64::MIN);
        if let Some(rack) = policy.hosts.get_mut("rack") {
            rack.limit = host_limit;
        }
        policy.providers.insert("provider".into(), provider_limit);

        let mut now = 1_000u64;
        let mut records: BTreeMap<String, Record> = BTreeMap::new();
        let mut ever_expired: BTreeSet<String> = BTreeSet::new();
        let mut seen_fences: BTreeSet<Fence> = BTreeSet::new();
        let mut last_fence = Fence(0);
        let mut child_seq = 0u32;

        for op in ops {
            if let LeaseOp::Advance { delta_ms } = op {
                now = now.saturating_add(delta_ms);
            }

            // Record any holds that have expired at `now`.
            for (k, rec) in &records {
                if matches!(rec.state_at(now, policy.hold_ttl_ms), StoredState::Expired { .. }) {
                    ever_expired.insert(k.clone());
                }
            }

            // Every previously expired key must still be expired (never revived).
            for k in &ever_expired {
                let rec = &records[k];
                prop_assert!(
                    matches!(rec.state_at(now, policy.hold_ttl_ms), StoredState::Expired { .. }),
                    "expired key {} revived at now={}: {:?}",
                    k,
                    now,
                    rec
                );
            }

            // Count live holds once through `Holds::record_at`.
            let mut holds = Holds::default();
            let mut expected_env: BTreeMap<String, u32> = BTreeMap::new();
            let mut expected_provider: BTreeMap<String, u32> = BTreeMap::new();
            for rec in records.values() {
                holds.record_at(rec, now, policy.hold_ttl_ms);
                if let StoredState::Held { environment, .. } = rec.state_at(now, policy.hold_ttl_ms) {
                    *expected_env.entry(environment.to_owned()).or_default() += 1;
                    *expected_provider.entry(provider_of(&rec.model).to_owned()).or_default() += 1;
                }
            }
            prop_assert_eq!(&holds.environments, &expected_env);
            prop_assert_eq!(&holds.providers, &expected_provider);

            // Live holds never exceed any configured limit.
            let rack_held: u32 = holds.environments.values().copied().sum();
            prop_assert!(rack_held <= host_limit, "host held {} > {}", rack_held, host_limit);
            let prov_held = holds.providers.get("provider").copied().unwrap_or_default();
            prop_assert!(prov_held <= provider_limit, "provider held {} > {}", prov_held, provider_limit);
            for &count in holds.environments.values() {
                prop_assert!(count <= 2, "env held {} > 2", count);
            }

            let sample = Sample {
                at_ms: now,
                active: 0,
                cpu_count: 16,
                cpu_used_percent: 0,
                available_mb: 32_000,
                healthy: true,
                projects: BTreeMap::from([("repo".into(), "proj".into())]),
                models: BTreeSet::from(["provider/model".into()]),
            };
            let samples = BTreeMap::from([("east".into(), sample.clone()), ("west".into(), sample)]);

            match op {
                LeaseOp::Advance { .. } => {}
                LeaseOp::Reserve { key, local } => {
                    let key_name = format!("k-{key}");
                    let existing = records.get(&key_name).cloned();
                    let was_expired = existing
                        .as_ref()
                        .is_some_and(|r| matches!(r.state_at(now, policy.hold_ttl_ms), StoredState::Expired { .. }));
                    let req = Request::Reserve {
                        key: key_name.clone(),
                        project: "repo".into(),
                        model: "provider/model".into(),
                        samples,
                        local: local.then(|| "laptop".into()),
                    };
                    let res = policy.transition(&req, existing.clone(), None, &holds, last_fence, now, STALE_MS);
                    if was_expired {
                        let Ok(Transition::Read(Reply::Expired { .. })) = res else {
                            return Err(TestCaseError::fail(format!(
                                "expired key {key_name} was not read as Expired: {res:?}"
                            )));
                        };
                        continue;
                    }
                    match res.map_err(TestCaseError::fail)? {
                        Transition::Save { decision, grant, .. } => {
                            prop_assert_eq!(decision.target.is_some(), grant.is_some());
                            if let Some(g) = grant {
                                prop_assert!(g.fence > last_fence, "fence {} did not grow past {}", g.fence, last_fence);
                                prop_assert!(seen_fences.insert(g.fence), "duplicate fence {}", g.fence);
                                prop_assert_eq!(g.granted_ms, now);
                                last_fence = g.fence;
                            }
                            records.insert(
                                key_name,
                                Record {
                                    project: "repo".into(),
                                    model: "provider/model".into(),
                                    environment: decision.target.map(|t| t.environment_id),
                                    child: None,
                                    withdrawn: false,
                                    ran_locally: None,
                                    granted_ms: grant.map(|g| g.granted_ms),
                                    fence: grant.map(|g| g.fence),
                                },
                            );
                        }
                        Transition::Local { environment, .. } => {
                            records.insert(
                                key_name,
                                Record {
                                    project: "repo".into(),
                                    model: "provider/model".into(),
                                    environment: None,
                                    child: None,
                                    withdrawn: false,
                                    ran_locally: Some(environment.to_owned()),
                                    granted_ms: None,
                                    fence: None,
                                },
                            );
                        }
                        Transition::Read(_) => {}
                        other => return Err(TestCaseError::fail(format!("unexpected reserve transition: {other:?}"))),
                    }
                }
                LeaseOp::Finish { key, fence_mode } => {
                    let key_name = format!("k-{key}");
                    let existing = records.get(&key_name).cloned();
                    let chosen_fence = pick_fence(fence_mode, existing.as_ref().and_then(|r| r.fence), last_fence);
                    child_seq += 1;
                    let child = format!("child-{child_seq}");
                    let req = Request::Finish {
                        key: key_name.clone(),
                        child: child.clone(),
                        fence: chosen_fence,
                    };
                    let res = policy.transition(&req, existing.clone(), None, &holds, last_fence, now, STALE_MS);
                    let Some(prev) = existing else {
                        prop_assert!(res.is_err());
                        continue;
                    };
                    let stale_fence = chosen_fence.is_some_and(|got| prev.fence != Some(got));
                    match prev.state_at(now, policy.hold_ttl_ms) {
                        StoredState::Expired { .. } => {
                            prop_assert!(res.is_err(), "finish succeeded on expired key {}", key_name);
                        }
                        StoredState::Held { .. } if stale_fence => {
                            prop_assert!(res.is_err(), "finish succeeded with stale fence {:?} vs {:?}", chosen_fence, prev.fence);
                        }
                        StoredState::Held { .. } => {
                            let Ok(Transition::Release { .. }) = res else {
                                return Err(TestCaseError::fail(format!("valid finish failed: {res:?}")));
                            };
                            if let Some(rec) = records.get_mut(&key_name) {
                                rec.child = Some(child);
                            }
                        }
                        _ => {
                            if stale_fence {
                                prop_assert!(res.is_err());
                            }
                        }
                    }
                }
                LeaseOp::NotStarted { key, fence_mode } => {
                    let key_name = format!("k-{key}");
                    let existing = records.get(&key_name).cloned();
                    let chosen_fence = pick_fence(fence_mode, existing.as_ref().and_then(|r| r.fence), last_fence);
                    let env = existing
                        .as_ref()
                        .and_then(|r| r.environment.clone())
                        .unwrap_or_else(|| "east".into());
                    let req = Request::NotStarted {
                        key: key_name.clone(),
                        environment: env,
                        fence: chosen_fence,
                    };
                    let res = policy.transition(&req, existing.clone(), None, &holds, last_fence, now, STALE_MS);
                    let Some(prev) = existing else {
                        prop_assert!(res.is_err());
                        continue;
                    };
                    let stale_fence = chosen_fence.is_some_and(|got| prev.fence != Some(got));
                    match prev.state_at(now, policy.hold_ttl_ms) {
                        StoredState::Expired { .. } => {
                            prop_assert!(res.is_err(), "not_started succeeded on expired key {}", key_name);
                        }
                        StoredState::Held { .. } if stale_fence => {
                            prop_assert!(res.is_err(), "not_started succeeded with stale fence {:?} vs {:?}", chosen_fence, prev.fence);
                        }
                        StoredState::Held { .. } => {
                            let Ok(Transition::Withdraw) = res else {
                                return Err(TestCaseError::fail(format!("valid not_started failed: {res:?}")));
                            };
                            if let Some(rec) = records.get_mut(&key_name) {
                                rec.withdrawn = true;
                            }
                        }
                        _ => {
                            if stale_fence {
                                prop_assert!(res.is_err());
                            }
                        }
                    }
                }
                LeaseOp::Status { key } => {
                    let key_name = format!("k-{key}");
                    let existing = records.get(&key_name).cloned();
                    let req = Request::Status { key: key_name.clone() };
                    let res = policy.transition(&req, existing.clone(), None, &holds, last_fence, now, STALE_MS);
                    if let Some(prev) = existing
                        && matches!(prev.state_at(now, policy.hold_ttl_ms), StoredState::Expired { .. })
                    {
                        prop_assert!(
                            matches!(res, Ok(Transition::Read(Reply::Expired { .. }))),
                            "status on expired key {} answered {:?}",
                            key_name,
                            res
                        );
                    }
                }
            }
        }
    }
}
