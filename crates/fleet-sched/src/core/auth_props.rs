//! Property tests for role-scoped credentials, route table completeness, and machine bindings.
//! 300 cases each. `PROPTEST_CASES` overrides that for a deeper run.

use std::collections::BTreeSet;

use proptest::prelude::*;

use super::*;

const MACHINES: [&str; 4] = ["mac-build-01", "linux-build-01", "linux-vm-01", "mac-mini-02"];

/// Independent hand-written expected policy for every `/v1` route as literal
/// `(method, path, required_role, binding)` tuples. Production `Route::required_role` and
/// `Route::binding` are verified against this fixture rather than used as their own oracle.
const EXPECTED_ROUTE_POLICY: &[(HttpMethod, &str, Role, RouteBinding)] = &[
    (HttpMethod::Post, "/threads", Role::Client, RouteBinding::None),
    (HttpMethod::Get, "/threads", Role::Client, RouteBinding::None),
    (HttpMethod::Post, "/jobs", Role::Client, RouteBinding::None),
    (HttpMethod::Get, "/jobs", Role::Client, RouteBinding::None),
    (HttpMethod::Get, "/jobs/{id}", Role::Client, RouteBinding::None),
    (HttpMethod::Get, "/jobs/{id}/wait", Role::Client, RouteBinding::None),
    (HttpMethod::Post, "/jobs/{id}/cancel", Role::Client, RouteBinding::None),
    (
        HttpMethod::Post,
        "/jobs/{id}/resolve",
        Role::Operator,
        RouteBinding::None,
    ),
    (
        HttpMethod::Post,
        "/machines/{machine}/quarantines/{attempt}/clear",
        Role::Operator,
        RouteBinding::None,
    ),
    (HttpMethod::Get, "/jobs/{id}/explain", Role::Client, RouteBinding::None),
    (HttpMethod::Get, "/jobs/{id}/logs", Role::Client, RouteBinding::None),
    (
        HttpMethod::Get,
        "/jobs/{id}/artifacts",
        Role::Client,
        RouteBinding::None,
    ),
    (
        HttpMethod::Get,
        "/jobs/{id}/artifacts/{index}",
        Role::Client,
        RouteBinding::None,
    ),
    (HttpMethod::Get, "/capacity", Role::Client, RouteBinding::None),
    (HttpMethod::Get, "/classes", Role::Client, RouteBinding::None),
    (HttpMethod::Put, "/bundles/{commit}", Role::Client, RouteBinding::None),
    (HttpMethod::Get, "/bundles/{commit}", Role::Worker, RouteBinding::None),
    (
        HttpMethod::Get,
        "/workers/{machine}/settings",
        Role::Worker,
        RouteBinding::WorkerMachine,
    ),
    (
        HttpMethod::Post,
        "/workers/{machine}/observe",
        Role::Worker,
        RouteBinding::WorkerMachine,
    ),
    (
        HttpMethod::Get,
        "/workers/{machine}/orders",
        Role::Worker,
        RouteBinding::WorkerMachine,
    ),
    (
        HttpMethod::Post,
        "/attempts/{attempt}/started",
        Role::Worker,
        RouteBinding::AttemptMachine,
    ),
    (
        HttpMethod::Post,
        "/attempts/{attempt}/heartbeat",
        Role::Worker,
        RouteBinding::AttemptMachine,
    ),
    (
        HttpMethod::Post,
        "/attempts/{attempt}/finished",
        Role::Worker,
        RouteBinding::AttemptMachine,
    ),
    (
        HttpMethod::Post,
        "/attempts/{attempt}/log",
        Role::Worker,
        RouteBinding::AttemptMachine,
    ),
    (
        HttpMethod::Post,
        "/attempts/{attempt}/artifacts",
        Role::Worker,
        RouteBinding::AttemptMachine,
    ),
    (
        HttpMethod::Put,
        "/attempts/{attempt}/artifacts/{index}",
        Role::Worker,
        RouteBinding::AttemptMachine,
    ),
];

fn expected_policy(route: Route) -> (Role, RouteBinding) {
    let key = (route.method(), route.path());
    EXPECTED_ROUTE_POLICY
        .iter()
        .find_map(|&(method, path, role, binding)| ((method, path) == key).then_some((role, binding)))
        .unwrap_or_else(|| {
            panic!(
                "route {route:?} ({} {}) missing from EXPECTED_ROUTE_POLICY",
                key.0, key.1
            )
        })
}

fn config() -> ProptestConfig {
    let base = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_some() {
        base
    } else {
        ProptestConfig { cases: 300, ..base }
    }
}

fn arb_route() -> impl Strategy<Value = Route> {
    (0..Route::ALL.len()).prop_map(|index| Route::ALL[index])
}

fn arb_bound_route() -> impl Strategy<Value = Route> {
    let bound: Vec<Route> = Route::ALL
        .iter()
        .copied()
        .filter(|&route| expected_policy(route).1 != RouteBinding::None)
        .collect();
    (0..bound.len()).prop_map(move |index| bound[index])
}

fn arb_machine() -> impl Strategy<Value = MachineId> {
    (0..MACHINES.len()).prop_map(|index| MachineId::from(MACHINES[index]))
}

fn arb_role() -> impl Strategy<Value = Role> {
    prop_oneof![Just(Role::Client), Just(Role::Worker), Just(Role::Operator)]
}

fn credential_set() -> (CredentialSet, Vec<(Grant, String)>) {
    let mut entries = vec![
        ("client-a", Grant::Client, "tok-client-a-1111111111111111".to_owned()),
        (
            "operator-a",
            Grant::Operator,
            "tok-operator-a-22222222222222".to_owned(),
        ),
    ];
    for (idx, machine) in MACHINES.iter().enumerate() {
        entries.push((
            match idx {
                0 => "worker-0",
                1 => "worker-1",
                2 => "worker-2",
                _ => "worker-3",
            },
            Grant::Worker {
                machine: MachineId::from(*machine),
            },
            format!("tok-worker-{idx}-33333333333333"),
        ));
    }
    let creds = entries
        .iter()
        .map(|(name, grant, secret)| Credential {
            caller: Caller {
                name: Principal::from(*name),
                grant: grant.clone(),
            },
            token: Token::parse(secret).unwrap_or_else(|e| panic!("valid fixture token: {e}")),
        })
        .collect();
    let set = CredentialSet::new(creds).unwrap_or_else(|e| panic!("valid fixture set: {e}"));
    let pairs = entries.into_iter().map(|(_, grant, secret)| (grant, secret)).collect();
    (set, pairs)
}

#[test]
fn route_table_has_unique_method_path_pairs_and_covers_every_variant() {
    // Exhaustive index mapping: adding a Route variant without adding it here fails to compile,
    // and failing to include it in Route::ALL fails the length assertion below.
    let index_of = |route: Route| -> usize {
        match route {
            Route::ThreadsHandle => 0,
            Route::ThreadsBoard => 1,
            Route::JobsSubmit => 2,
            Route::JobsList => 3,
            Route::JobGet => 4,
            Route::JobWait => 5,
            Route::JobCancel => 6,
            Route::JobResolve => 7,
            Route::QuarantineClear => 8,
            Route::JobExplain => 9,
            Route::JobLogs => 10,
            Route::JobArtifacts => 11,
            Route::JobArtifactFile => 12,
            Route::Capacity => 13,
            Route::Classes => 14,
            Route::BundlePut => 15,
            Route::BundleGet => 16,
            Route::WorkerSettings => 17,
            Route::WorkerObserve => 18,
            Route::WorkerOrders => 19,
            Route::AttemptStarted => 20,
            Route::AttemptHeartbeat => 21,
            Route::AttemptFinished => 22,
            Route::AttemptLog => 23,
            Route::AttemptArtifactsManifest => 24,
            Route::AttemptArtifactFile => 25,
        }
    };
    let mut seen_indices = BTreeSet::new();
    let mut seen_endpoints = BTreeSet::new();
    for &route in Route::ALL {
        assert!(seen_indices.insert(index_of(route)), "duplicate route {route:?}");
        assert!(
            seen_endpoints.insert((route.method(), route.path())),
            "duplicate method/path for {route:?}"
        );
        if route.binding() != RouteBinding::None {
            assert_eq!(
                route.required_role(),
                Role::Worker,
                "machine-bound route {route:?} must require Worker role"
            );
        }
    }
    assert_eq!(seen_indices.len(), 26, "Route::ALL must include every Route variant");
}

#[test]
fn production_route_table_matches_expected_policy_fixture() {
    let expected: BTreeSet<(HttpMethod, &str, Role, RouteBinding)> = EXPECTED_ROUTE_POLICY.iter().copied().collect();
    assert_eq!(
        expected.len(),
        EXPECTED_ROUTE_POLICY.len(),
        "EXPECTED_ROUTE_POLICY must have no duplicate entries"
    );
    let expected_endpoints: BTreeSet<(HttpMethod, &str)> = EXPECTED_ROUTE_POLICY
        .iter()
        .map(|&(method, path, _, _)| (method, path))
        .collect();
    assert_eq!(
        expected_endpoints.len(),
        EXPECTED_ROUTE_POLICY.len(),
        "EXPECTED_ROUTE_POLICY must have unique (method, path) pairs"
    );

    let actual: BTreeSet<(HttpMethod, &str, Role, RouteBinding)> = Route::ALL
        .iter()
        .map(|&route| (route.method(), route.path(), route.required_role(), route.binding()))
        .collect();
    assert_eq!(actual.len(), Route::ALL.len(), "Route::ALL must have no duplicates");
    assert_eq!(
        actual, expected,
        "production Route table drifted from EXPECTED_ROUTE_POLICY"
    );
}

#[test]
fn token_debug_never_leaks_secret_and_rejects_empty() {
    let secret = "super-secret-throwaway-token-xyz";
    let token = Token::parse(secret).unwrap_or_else(|e| panic!("valid token: {e}"));
    let formatted = format!("{token:?}");
    assert!(!formatted.contains(secret), "Token::fmt leaked secret: {formatted}");
    assert_eq!(Token::parse(""), Err(AuthError::EmptyToken));
    assert_eq!(Token::parse("   \n\t "), Err(AuthError::EmptyToken));
}

#[test]
fn credential_set_rejects_empty_duplicate_names_and_duplicate_tokens() {
    assert_eq!(CredentialSet::new(Vec::new()).unwrap_err(), AuthError::NoCredentials);
    let c1 = Credential {
        caller: Caller {
            name: Principal::from("dup"),
            grant: Grant::Client,
        },
        token: Token::parse("tok-one").unwrap_or_else(|e| panic!("{e}")),
    };
    let c2 = Credential {
        caller: Caller {
            name: Principal::from("dup"),
            grant: Grant::Operator,
        },
        token: Token::parse("tok-two").unwrap_or_else(|e| panic!("{e}")),
    };
    assert_eq!(
        CredentialSet::new(vec![c1.clone(), c2]).unwrap_err(),
        AuthError::DuplicateName(Principal::from("dup"))
    );
    let c3 = Credential {
        caller: Caller {
            name: Principal::from("other"),
            grant: Grant::Operator,
        },
        token: Token::parse("tok-one").unwrap_or_else(|e| panic!("{e}")),
    };
    assert_eq!(
        CredentialSet::new(vec![c1, c3]).unwrap_err(),
        AuthError::DuplicateToken {
            first: Principal::from("dup"),
            second: Principal::from("other"),
        }
    );
}

proptest! {
    #![proptest_config(config())]

    /// No credential is ever accepted outside its role and machine binding, and every credential
    /// is accepted on its own routes with matching binding (positive control).
    #[test]
    fn no_credential_accepted_outside_role_and_machine_binding(
        cred_idx in 0..6usize,
        route in arb_route(),
        target_machine in prop::option::of(arb_machine()),
    ) {
        let (set, pairs) = credential_set();
        let (grant, secret) = &pairs[cred_idx];
        let (expected_role, expected_binding) = expected_policy(route);
        let result = authorize(&set, Some(secret.as_str()), route, target_machine.as_ref());

        let expected_ok = grant.role() == expected_role
            && match expected_binding {
                RouteBinding::None => true,
                RouteBinding::WorkerMachine | RouteBinding::AttemptMachine => {
                    target_machine.is_some() && grant.machine() == target_machine.as_ref()
                }
            };

        if expected_ok {
            let caller = result.expect("matching role and binding must be accepted");
            prop_assert_eq!(caller.role(), expected_role);
            if expected_binding != RouteBinding::None {
                prop_assert_eq!(caller.machine(), target_machine.as_ref());
            }
        } else {
            let err = result.expect_err("out-of-scope credential must be refused");
            match err {
                AuthFailure::Forbidden(AccessDenied::WrongRole { required, actual }) => {
                    prop_assert_eq!(required, expected_role);
                    prop_assert_eq!(actual, grant.role());
                    prop_assert_ne!(required, actual);
                }
                AuthFailure::Forbidden(AccessDenied::WrongMachine { bound, target, .. }) => {
                    prop_assert_eq!(grant.role(), Role::Worker);
                    prop_assert_eq!(Some(&bound), grant.machine());
                    prop_assert_eq!(Some(&target), target_machine.as_ref());
                    prop_assert_ne!(bound, target);
                }
                AuthFailure::Forbidden(AccessDenied::MissingTargetMachine) => {
                    prop_assert_ne!(expected_binding, RouteBinding::None);
                    prop_assert!(target_machine.is_none());
                }
                AuthFailure::Unauthenticated => {
                    prop_assert!(false, "known token should fail with Forbidden, not Unauthenticated");
                }
            }
        }
    }

    /// Positive control: every role has routes that accept it when binding matches.
    #[test]
    fn positive_control_each_role_is_accepted_on_its_own_routes(
        role in arb_role(),
        machine in arb_machine(),
    ) {
        let (set, pairs) = credential_set();
        let secret = pairs
            .iter()
            .find_map(|(grant, secret)| {
                let matches = match (role, grant) {
                    (Role::Client, Grant::Client) | (Role::Operator, Grant::Operator) => true,
                    (Role::Worker, Grant::Worker { machine: bound }) => bound == &machine,
                    _ => false,
                };
                matches.then_some(secret.as_str())
            })
            .expect("fixture has credential for every role and machine");

        let own_routes: Vec<Route> = Route::ALL
            .iter()
            .copied()
            .filter(|&r| expected_policy(r).0 == role)
            .collect();
        prop_assert!(!own_routes.is_empty(), "every role must own at least one route");

        for route in own_routes {
            let target = (expected_policy(route).1 != RouteBinding::None).then_some(&machine);
            let caller = authorize(&set, Some(secret), route, target)
                .expect("credential must be accepted on its own route");
            prop_assert_eq!(caller.role(), role);
        }
    }

    /// Negative controls: unknown token, empty token, and missing token are always Unauthenticated
    /// on every route regardless of target machine.
    #[test]
    fn negative_controls_unknown_empty_or_missing_tokens_are_always_unauthenticated(
        unknown in "[a-zA-Z0-9_-]{0,40}",
        route in arb_route(),
        target_machine in prop::option::of(arb_machine()),
    ) {
        let (set, pairs) = credential_set();
        prop_assume!(pairs.iter().all(|(_, secret)| secret != &unknown));

        prop_assert_eq!(
            authorize(&set, None, route, target_machine.as_ref()),
            Err(AuthFailure::Unauthenticated)
        );
        prop_assert_eq!(
            authorize(&set, Some(""), route, target_machine.as_ref()),
            Err(AuthFailure::Unauthenticated)
        );
        prop_assert_eq!(
            authorize(&set, Some(unknown.as_str()), route, target_machine.as_ref()),
            Err(AuthFailure::Unauthenticated)
        );
    }

    /// Negative control: wrong machine is always refused on every machine-bound worker route.
    #[test]
    fn negative_control_wrong_machine_always_refused(
        bound_idx in 0..MACHINES.len(),
        offset in 1..MACHINES.len(),
        route in arb_bound_route(),
    ) {
        let target_idx = (bound_idx + offset) % MACHINES.len();
        let (set, pairs) = credential_set();
        let bound = MachineId::from(MACHINES[bound_idx]);
        let target = MachineId::from(MACHINES[target_idx]);
        let secret = pairs
            .iter()
            .find_map(|(grant, secret)| (grant.machine() == Some(&bound)).then_some(secret.as_str()))
            .expect("worker credential exists");

        let err = authorize(&set, Some(secret), route, Some(&target))
            .expect_err("wrong machine must be refused");
        let is_wrong_machine = matches!(err, AuthFailure::Forbidden(AccessDenied::WrongMachine { .. }));
        prop_assert!(is_wrong_machine, "expected WrongMachine, got {err:?}");
    }

    /// Negative control: legacy single client credential is refused on every worker and operator route.
    #[test]
    fn negative_control_legacy_client_refused_on_worker_and_operator_routes(
        route in arb_route(),
        target_machine in prop::option::of(arb_machine()),
    ) {
        let legacy_secret = "tok-legacy-shared-4444444444444";
        let set = CredentialSet::new(vec![Credential {
            caller: Caller {
                name: Principal::from("legacy-client"),
                grant: Grant::Client,
            },
            token: Token::parse(legacy_secret).expect("valid token"),
        }])
        .expect("valid set");

        let (expected_role, _) = expected_policy(route);
        let res = authorize(&set, Some(legacy_secret), route, target_machine.as_ref());
        if expected_role == Role::Client {
            prop_assert!(res.is_ok());
        } else {
            prop_assert_eq!(
                res,
                Err(AuthFailure::Forbidden(AccessDenied::WrongRole {
                    required: expected_role,
                    actual: Role::Client,
                }))
            );
        }
    }

    /// Route::resolve returns Matched for every table entry, MethodNotAllowed for unlisted methods
    /// on known paths, and NotFound for unknown or trailing-slash paths.
    #[test]
    fn route_resolve_matches_table_and_denies_unlisted(
        route in arb_route(),
        extra_segment in "[a-z0-9_-]{1,16}",
    ) {
        prop_assert_eq!(
            Route::resolve(Some(route.method()), route.path()),
            RouteMatch::Matched(route)
        );
        prop_assert_eq!(Route::resolve(None, route.path()), RouteMatch::MethodNotAllowed);

        for candidate in [HttpMethod::Get, HttpMethod::Post, HttpMethod::Put] {
            let expected = Route::ALL
                .iter()
                .copied()
                .find(|r| r.method() == candidate && r.path() == route.path())
                .map_or(RouteMatch::MethodNotAllowed, RouteMatch::Matched);
            prop_assert_eq!(Route::resolve(Some(candidate), route.path()), expected);
        }

        let trailing = format!("{}/", route.path());
        let unlisted = format!("/unlisted/{extra_segment}");
        for bad_path in [trailing.as_str(), unlisted.as_str(), "", "/v1/jobs"] {
            prop_assert_eq!(Route::resolve(Some(route.method()), bad_path), RouteMatch::NotFound);
            prop_assert_eq!(Route::resolve(None, bad_path), RouteMatch::NotFound);
        }
    }
}
