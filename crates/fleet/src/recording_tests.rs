use chrono::{TimeZone, Utc};
use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;
use crate::model::{Polled, Timed};

/// A `pr-evidence-api/1` body in the shape Slopalytics' `summarize` returns, extra parts included.
fn sample_body() -> Value {
    let machine = |key: &str, stale: bool| {
        json!({
            "machine": key, "scannedAt": "2026-12-07T09:30:00.000Z", "source": "live", "stale": stale,
            "cirro": "0.4.0", "lastAttempt": {
                "attempt": "a1", "at": "2026-12-07T09:00:00.000Z", "tool": "cirro", "purpose": "test",
                "step": "share", "result": "succeeded", "error": null, "reviewed": true
            },
            "attempts": { "total": 3, "succeeded": 2, "failed": 1, "rejected": 0 },
            "partialLastLine": 0, "invalidLines": 0
        })
    };
    json!({
        "schema": "pr-evidence-api/1",
        "generatedAt": "2026-12-07T10:00:00.000Z",
        "windowDays": 30,
        "staleAfterHours": 2,
        "machines": SlopalyticsMachine::ALL.map(|m| machine(m.as_str(), m == SlopalyticsMachine::Macbook)),
        "evidence": {
            "attributedAt": "2026-12-07T09:45:00.000Z",
            "attributionStale": false,
            "total": { "uiPrs": 9, "withProof": 5, "unverified": 1, "rate": 0.5555 },
            "byRepo": [{ "repo": "acme/app", "uiPrs": 9, "withProof": 5, "unverified": 1, "rate": 0.5555 }],
            "byMachine": [
                { "machine": "aojdevlinux", "uiPrs": 5, "withProof": 3, "unverified": 1, "rate": 0.6 },
                { "machine": "mixed", "uiPrs": 2, "withProof": 2, "unverified": 0, "rate": 1 },
                { "machine": "unknown", "uiPrs": 2, "withProof": 0, "unverified": 0, "rate": 0 }
            ],
            "byModel": [{ "model": "opus", "uiPrs": 9, "withProof": 5, "unverified": 1, "rate": 0.5555 }],
            "reasons": [{ "reason": "no-caption", "count": 4 }]
        },
        "failures": [{ "error": "timeout", "count": 1 }],
        "media": [{ "kind": "image", "stage": "raw", "count": 2, "maxBytes": 1000, "overLimit": 0 }]
    })
}

fn read(evidence: PrEvidence) -> Polled<PrEvidence> {
    Polled::read(Timed::new(Utc::now(), evidence))
}

fn sample() -> PrEvidence {
    parse_pr_evidence(&serde_json::to_vec(&sample_body()).unwrap()).unwrap()
}

#[test]
fn the_contract_body_decodes_into_the_row() {
    let view = recording_view(
        Some(SlopalyticsMachine::Aojdevlinux),
        &read(sample()),
        Some(Ok(&CirroFact::Installed("cirro 0.4.0".into()))),
        Utc.with_ymd_and_hms(2026, 12, 7, 10, 0, 0).unwrap(),
    );
    assert_eq!(
        view,
        RecordingView {
            cirro: CirroView::Installed {
                version: "cirro 0.4.0".into()
            },
            evidence: RecordingEvidence::Current {
                machine: SlopalyticsMachine::Aojdevlinux,
                generated_at: Utc.with_ymd_and_hms(2026, 12, 7, 10, 0, 0).unwrap(),
                scan_stale: false,
                attribution_stale: false,
                scanned_at: Some(Utc.with_ymd_and_hms(2026, 12, 7, 9, 30, 0).unwrap()),
                last_attempt: Some(Attempt {
                    at: Utc.with_ymd_and_hms(2026, 12, 7, 9, 0, 0).unwrap(),
                    tool: "cirro".into(),
                    step: "share".into(),
                    result: AttemptResult::Succeeded,
                    error: None,
                }),
                window_days: 30,
                proof: ProofView::Counts {
                    ui_prs: 5,
                    with_proof: 3,
                    unverified: 1,
                    summary: "3 of 5 UI PRs with proof (1 unverified)".into(),
                    rate: "60%".into(),
                },
            },
        }
    );
}

#[test]
fn a_wrong_or_missing_schema_is_an_error_not_a_guess() {
    for schema in [json!("pr-evidence-api/2"), json!(1), Value::Null] {
        let mut body = sample_body();
        body["schema"] = schema;
        assert!(matches!(
            parse_pr_evidence(&serde_json::to_vec(&body).unwrap()),
            Err(SlopalyticsError::Schema { .. })
        ));
    }
    let mut body = sample_body();
    body.as_object_mut().unwrap().remove("schema");
    assert_eq!(
        parse_pr_evidence(&serde_json::to_vec(&body).unwrap()),
        Err(SlopalyticsError::Schema { found: "none".into() })
    );
}

/// Keys outside the fleet: the API's `mixed` and `unknown`, and names this app doesn't know.
fn other_key() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("mixed".to_string()),
        Just("unknown".to_string()),
        "[a-z]{1,8}".prop_filter("not a fleet machine", |k| SlopalyticsMachine::parse(k).is_none()),
    ]
}

/// Six hours from 2026-12-07T06:00Z, so ages cross the 2 hour limit both ways.
fn instant() -> impl Strategy<Value = chrono::DateTime<Utc>> {
    (0i64..6 * 3600).prop_map(|s| Utc.with_ymd_and_hms(2026, 12, 7, 6, 0, 0).unwrap() + chrono::Duration::seconds(s))
}

fn time() -> impl Strategy<Value = Value> {
    prop_oneof![1 => Just(Value::Null), 4 => instant().prop_map(|t| json!(t.to_rfc3339()))]
}

fn attempt() -> impl Strategy<Value = Value> {
    let result = proptest::sample::select(vec!["succeeded", "failed", "rejected"]);
    prop_oneof![
        1 => Just(Value::Null),
        3 => (instant(), result, proptest::option::of("[ -~]{0,20}"), any::<bool>()).prop_map(|(at, result, error, reviewed)| {
            json!({ "attempt": "x", "at": at.to_rfc3339(), "tool": "cirro",
                    "purpose": "test", "step": "capture", "result": result, "error": error, "reviewed": reviewed })
        }),
    ]
}

fn machine_row(key: String) -> impl Strategy<Value = Value> {
    (time(), any::<bool>(), attempt(), any::<bool>()).prop_map(move |(scanned, stale, last, extra)| {
        let mut row = json!({ "machine": key, "scannedAt": scanned, "stale": stale, "lastAttempt": last,
                              "attempts": { "total": 0, "succeeded": 0, "failed": 0, "rejected": 0 } });
        if extra {
            row["addedLater"] = json!({ "any": [1, 2] });
        }
        row
    })
}

/// Mostly counts that add up, so most bodies decode, and sometimes counts that don't.
fn counts_row(key: String) -> impl Strategy<Value = Value> {
    let consistent = (0u32..40)
        .prop_flat_map(|ui| (Just(ui), 0..=ui))
        .prop_flat_map(|(ui, proof)| (Just(ui), Just(proof), 0..=proof));
    let counts = prop_oneof![9 => consistent, 1 => (0u32..6, 0u32..6, 0u32..6)];
    counts.prop_map(move |(ui, proof, unverified)| {
        json!({ "machine": key, "uiPrs": ui, "withProof": proof, "unverified": unverified, "rate": null })
    })
}

fn rows<F, S>(keys: Vec<String>, row: F) -> impl Strategy<Value = Vec<Value>>
where
    F: Fn(String) -> S,
    S: Strategy<Value = Value> + 'static,
{
    keys.into_iter().map(row).collect::<Vec<_>>()
}

/// Bodies near the contract: each fleet machine once, sometimes one left out or one twice, plus
/// keys outside the fleet, counts that don't add up, extra fields and the odd wrong schema.
fn body() -> impl Strategy<Value = Value> {
    let fleet = SlopalyticsMachine::ALL.map(|m| m.as_str().to_string()).to_vec();
    let schema = prop_oneof![9 => Just(json!(API_SCHEMA)), 1 => Just(json!("pr-evidence-api/0"))];
    let machine_keys = (
        proptest::sample::subsequence(fleet.clone(), 5..=6),
        prop::collection::vec(other_key(), 0..3),
        prop_oneof![9 => Just(None), 1 => proptest::sample::select(fleet.clone()).prop_map(Some)],
    )
        .prop_map(|(mut keys, others, twice)| {
            keys.extend(others);
            keys.extend(twice);
            keys
        })
        .prop_flat_map(|keys| rows(keys, machine_row));
    let count_keys = (
        proptest::sample::subsequence(fleet.clone(), 0..=3),
        prop::collection::vec(other_key(), 0..2),
        prop_oneof![9 => Just(None), 1 => proptest::sample::select(fleet).prop_map(Some)],
    )
        .prop_map(|(mut keys, others, twice)| {
            keys.extend(others);
            keys.extend(twice);
            keys
        })
        .prop_flat_map(|keys| rows(keys, counts_row));
    (schema, machine_keys, count_keys, time(), any::<bool>(), 0u32..120).prop_map(
        |(schema, machines, by_machine, attributed_at, attribution_stale, days)| {
            json!({
                "schema": schema, "generatedAt": "2026-12-07T10:00:00Z", "windowDays": days, "machines": machines,
                "evidence": { "attributedAt": attributed_at, "attributionStale": attribution_stale, "byMachine": by_machine }
            })
        },
    )
}

/// How many rows of `list` name `key`.
fn rows_named(list: &Value, key: &str) -> usize {
    list.as_array()
        .unwrap()
        .iter()
        .filter(|row| row["machine"] == key)
        .count()
}

/// Missing, or older than 2 hours at `now`.
fn too_old(at: &Value, now: chrono::DateTime<Utc>) -> bool {
    at.as_str().is_none_or(|t| {
        now - chrono::DateTime::parse_from_rfc3339(t).unwrap().with_timezone(&Utc) > chrono::Duration::hours(2)
    })
}

fn fleet_machine() -> impl Strategy<Value = SlopalyticsMachine> {
    proptest::sample::select(SlopalyticsMachine::ALL.to_vec())
}

fn cirro_read() -> impl Strategy<Value = Option<Result<CirroFact, String>>> {
    let fact = prop_oneof![
        "[ -~]{0,20}".prop_map(CirroFact::Installed),
        Just(CirroFact::NotInstalled),
        "[ -~]{0,20}".prop_map(CirroFact::Failed),
        Just(CirroFact::TimedOut),
        Just(CirroFact::NotReported),
    ];
    proptest::option::of(prop_oneof![fact.prop_map(Ok), "[ -~]{1,20}".prop_map(Err)])
}

fn as_read(cirro: &Option<Result<CirroFact, String>>) -> CirroRead<'_> {
    cirro.as_ref().map(|r| r.as_ref().map_err(String::as_str))
}

/// The JSON row for `machine`. A body that decodes has exactly one.
fn row_for(body: &Value, machine: SlopalyticsMachine) -> &Value {
    body["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["machine"] == machine.as_str())
        .unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// Any body that decodes gives a row for every machine. A part is stale exactly when the API
    /// says so or its time is missing or older than 2 hours now (invariant 8).
    #[test]
    fn stale_shows_when_the_api_says_stale_or_the_data_is_old(body in body(), cirro in cirro_read(), now in instant()) {
        let Ok(evidence) = parse_pr_evidence(&serde_json::to_vec(&body).unwrap()) else {
            return Ok(());
        };
        let api = read(evidence);
        for machine in SlopalyticsMachine::ALL {
            let view = recording_view(Some(machine), &api, as_read(&cirro), now);
            let RecordingEvidence::Current { scan_stale, attribution_stale, .. } = view.evidence else {
                return Err(TestCaseError::fail("a current read shows current evidence"));
            };
            let row = row_for(&body, machine);
            prop_assert_eq!(scan_stale, row["stale"].as_bool().unwrap() || too_old(&row["scannedAt"], now));
            let evidence = &body["evidence"];
            prop_assert_eq!(attribution_stale, evidence["attributionStale"].as_bool().unwrap() || too_old(&evidence["attributedAt"], now));
        }
    }

    /// A failed latest read shows the cause and no numbers, only when the older good read came in.
    #[test]
    fn a_down_api_never_shows_numbers(body in body(), machine in fleet_machine(), reason in "[ -~]{1,40}", earlier in any::<bool>()) {
        let mut api = Polled::default();
        if earlier && let Ok(evidence) = parse_pr_evidence(&serde_json::to_vec(&body).unwrap()) {
            api = read(evidence);
        }
        let last_good_at = api.last_good().map(|r| r.at);
        let at = Utc::now();
        api.record(Err(Timed::new(at, reason.clone())));
        prop_assert_eq!(recording_view(Some(machine), &api, None, at).evidence, RecordingEvidence::Down { reason, since: at, last_good_at });
    }

    /// The rate shows 0% only when UI PRs exist and none has proof, and 100% only when all do.
    #[test]
    fn rate_text_matches_the_counts(ui in 0u32..1000, proof in 0u32..1000, unverified in 0u32..1000) {
        let Some(counts) = ProofCounts::new(ui, proof, unverified) else {
            prop_assert!(unverified > proof || proof > ui);
            return Ok(());
        };
        match proof_view(counts) {
            ProofView::NoUiPrs => prop_assert_eq!(ui, 0),
            ProofView::Counts { rate, summary, .. } => {
                prop_assert!(ui > 0);
                prop_assert_eq!(rate == "0%", proof * 100 < ui);
                prop_assert_eq!(rate == "100%", proof == ui);
                prop_assert!(summary.starts_with(&format!("{proof} of {ui} ")), "{}", summary);
                prop_assert!(summary.ends_with(&format!("({unverified} unverified)")), "{}", summary);
            }
        }
    }

    /// A body decodes exactly when it has the schema, each fleet machine once, each fleet machine
    /// at most once in the counts, and counts that add up.
    #[test]
    fn bodies_decode_exactly_when_they_keep_the_contract(body in body()) {
        let evidence = &body["evidence"]["byMachine"];
        let bad = evidence.as_array().unwrap().iter().any(|row| {
            SlopalyticsMachine::parse(row["machine"].as_str().unwrap()).is_some()
                && (row["unverified"].as_u64() > row["withProof"].as_u64() || row["withProof"].as_u64() > row["uiPrs"].as_u64())
        });
        let once = SlopalyticsMachine::ALL.iter().all(|m| rows_named(&body["machines"], m.as_str()) == 1)
            && SlopalyticsMachine::ALL.iter().all(|m| rows_named(evidence, m.as_str()) <= 1);
        let parsed = parse_pr_evidence(&serde_json::to_vec(&body).unwrap());
        if body["schema"] != API_SCHEMA {
            let schema_error = matches!(parsed, Err(SlopalyticsError::Schema { .. }));
            prop_assert!(schema_error, "{:?}", parsed);
        } else {
            prop_assert_eq!(parsed.is_ok(), once && !bad, "{:?}", parsed);
        }
    }

    /// A host without a Slopalytics key is "not linked" whatever the API says, and the Cirro
    /// part never depends on the API.
    #[test]
    fn the_two_reads_stay_independent(body in body(), machine in proptest::option::of(fleet_machine()), cirro in cirro_read(), now in instant()) {
        let api = parse_pr_evidence(&serde_json::to_vec(&body).unwrap()).map_or_else(|_| Polled::default(), read);
        let view = recording_view(machine, &api, as_read(&cirro), now);
        if machine.is_none() {
            prop_assert_eq!(&view.evidence, &RecordingEvidence::NotLinked);
        }
        prop_assert_eq!(view.cirro, recording_view(None, &Polled::default(), as_read(&cirro), now).cirro);
    }
}
