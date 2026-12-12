//! The Recording row: whether a machine can record UI proof with Cirro, and how many of its
//! merged UI pull requests carry that proof.
//!
//! Two reads feed it. The machine check reads `cirro --version` over the same SSH session as
//! the other host facts. Slopalytics serves the evidence numbers as `pr-evidence-api/1`, which
//! [`parse_pr_evidence`] decodes once at the edge. [`recording_view`] turns both into the row.

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::model::Polled;

/// The only API schema this app reads. A new contract gets a new name.
pub const API_SCHEMA: &str = "pr-evidence-api/1";

/// A report or an attribution older than this shows as stale (pr-evidence/1 invariant 8).
pub const STALE_AFTER: chrono::TimeDelta = chrono::TimeDelta::hours(2);

/// Limit for one Slopalytics read, connection included.
pub const SLOPALYTICS_TIMEOUT: Duration = Duration::from_secs(10);

/// A machine as Slopalytics names it. The inventory links a host to one with `slopalytics = "…"`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS, schemars::JsonSchema,
)]
#[ts(export)]
pub enum SlopalyticsMachine {
    #[serde(rename = "macmini")]
    Macmini,
    #[serde(rename = "aojdevmac-m5")]
    AojdevmacM5,
    #[serde(rename = "aojdevlinux")]
    Aojdevlinux,
    #[serde(rename = "aojdevlinux2")]
    Aojdevlinux2,
    #[serde(rename = "dev-substrate")]
    DevSubstrate,
    #[serde(rename = "macbook")]
    Macbook,
}

impl SlopalyticsMachine {
    /// Every machine the API reports, in its order.
    pub const ALL: [Self; 6] = [
        Self::Macmini,
        Self::AojdevmacM5,
        Self::Aojdevlinux,
        Self::Aojdevlinux2,
        Self::DevSubstrate,
        Self::Macbook,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Macmini => "macmini",
            Self::AojdevmacM5 => "aojdevmac-m5",
            Self::Aojdevlinux => "aojdevlinux",
            Self::Aojdevlinux2 => "aojdevlinux2",
            Self::DevSubstrate => "dev-substrate",
            Self::Macbook => "macbook",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == value)
    }
}

/// How the last recording attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub enum AttemptResult {
    Succeeded,
    Failed,
    /// The recording ran, and a review or a check turned it down.
    Rejected,
}

/// The newest step of a machine's last recording attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export, rename = "RecordingAttempt")]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    pub at: DateTime<Utc>,
    /// The recording tool: `cirro`, `agent-browser`, `before-and-after` or `other`.
    pub tool: String,
    /// The step it reached: `setup`, `capture`, `edit` or `share`.
    pub step: String,
    pub result: AttemptResult,
    pub error: Option<String>,
}

/// Merged UI pull requests and how many carry captioned proof.
///
/// Holds `unverified <= with_proof <= ui_prs`: [`parse_pr_evidence`] refuses any other counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProofCounts {
    ui_prs: u32,
    with_proof: u32,
    unverified: u32,
}

impl ProofCounts {
    pub fn new(ui_prs: u32, with_proof: u32, unverified: u32) -> Option<Self> {
        (unverified <= with_proof && with_proof <= ui_prs).then_some(Self {
            ui_prs,
            with_proof,
            unverified,
        })
    }
}

/// One machine's usage report, as Slopalytics last scanned it.
#[derive(Debug, Clone, PartialEq)]
pub struct MachineEvidence {
    pub scanned_at: Option<DateTime<Utc>>,
    /// The scan is missing or older than the API's stale limit (two hours).
    pub stale: bool,
    pub last_attempt: Option<Attempt>,
}

/// A decoded `pr-evidence-api/1` body: every fleet machine, and proof counts by machine.
#[derive(Debug, Clone, PartialEq)]
pub struct PrEvidence {
    pub generated_at: DateTime<Utc>,
    pub window_days: u32,
    /// Attribution to machines through T3 thread links is missing or older than two hours.
    pub attribution_stale: bool,
    pub attributed_at: Option<DateTime<Utc>>,
    /// Holds every [`SlopalyticsMachine`]: [`parse_pr_evidence`] refuses a body without one.
    machines: BTreeMap<SlopalyticsMachine, MachineEvidence>,
    /// Only machines with attributed UI pull requests. `mixed` and `unknown` are not here.
    by_machine: BTreeMap<SlopalyticsMachine, ProofCounts>,
}

impl PrEvidence {
    pub fn machine(&self, machine: SlopalyticsMachine) -> &MachineEvidence {
        self.machines
            .get(&machine)
            .expect("parse_pr_evidence refuses a body that leaves out a fleet machine")
    }

    pub fn proof(&self, machine: SlopalyticsMachine) -> Option<ProofCounts> {
        self.by_machine.get(&machine).copied()
    }
}

/// Why a Slopalytics read gave no evidence. The text is shown to the user as is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SlopalyticsError {
    #[error("Couldn't reach the Slopalytics API: {0}")]
    Unreachable(String),
    #[error("The Slopalytics API didn't answer within {} seconds.", SLOPALYTICS_TIMEOUT.as_secs())]
    TimedOut,
    #[error("The Slopalytics API answered HTTP {0}.")]
    Status(u16),
    #[error("The Slopalytics API sent schema {found}, not {API_SCHEMA}.")]
    Schema { found: String },
    #[error("The Slopalytics API sent a body this app can't read: {0}")]
    Body(String),
}

#[derive(Deserialize)]
struct Envelope {
    schema: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiBody {
    generated_at: DateTime<Utc>,
    window_days: u32,
    machines: Vec<ApiMachine>,
    evidence: ApiEvidence,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiMachine {
    machine: String,
    scanned_at: Option<DateTime<Utc>>,
    stale: bool,
    last_attempt: Option<Attempt>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiEvidence {
    attributed_at: Option<DateTime<Utc>>,
    attribution_stale: bool,
    by_machine: Vec<ApiCounts>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiCounts {
    machine: String,
    ui_prs: u32,
    with_proof: u32,
    unverified: u32,
}

/// Decodes a `/api/pr-evidence` body. Fields the API adds later are ignored, and so are
/// machine keys this app doesn't know. A body for another schema, without a fleet machine, with
/// a machine twice, or with counts that don't add up is refused.
pub fn parse_pr_evidence(body: &[u8]) -> Result<PrEvidence, SlopalyticsError> {
    let body_error = |e: serde_json::Error| SlopalyticsError::Body(e.to_string());
    let envelope: Envelope = serde_json::from_slice(body).map_err(body_error)?;
    match envelope.schema {
        Some(serde_json::Value::String(name)) if name == API_SCHEMA => {}
        Some(serde_json::Value::String(name)) => {
            return Err(SlopalyticsError::Schema {
                found: format!("{name:?}"),
            });
        }
        Some(other) => {
            return Err(SlopalyticsError::Schema {
                found: other.to_string(),
            });
        }
        None => return Err(SlopalyticsError::Schema { found: "none".into() }),
    }
    let api: ApiBody = serde_json::from_slice(body).map_err(body_error)?;
    let mut machines = BTreeMap::new();
    for m in api.machines {
        let Some(key) = SlopalyticsMachine::parse(&m.machine) else {
            continue;
        };
        let report = MachineEvidence {
            scanned_at: m.scanned_at,
            stale: m.stale,
            last_attempt: m.last_attempt,
        };
        if machines.insert(key, report).is_some() {
            return Err(SlopalyticsError::Body(format!("it reports {} twice.", m.machine)));
        }
    }
    if let Some(missing) = SlopalyticsMachine::ALL.into_iter().find(|m| !machines.contains_key(m)) {
        return Err(SlopalyticsError::Body(format!(
            "it has no report for {}.",
            missing.as_str()
        )));
    }
    let mut by_machine = BTreeMap::new();
    for row in api.evidence.by_machine {
        let Some(key) = SlopalyticsMachine::parse(&row.machine) else {
            continue;
        };
        let counts = ProofCounts::new(row.ui_prs, row.with_proof, row.unverified).ok_or_else(|| {
            SlopalyticsError::Body(format!(
                "the counts for {} don't add up ({} UI PRs, {} with proof, {} unverified).",
                row.machine, row.ui_prs, row.with_proof, row.unverified
            ))
        })?;
        if by_machine.insert(key, counts).is_some() {
            return Err(SlopalyticsError::Body(format!("it lists {} twice.", row.machine)));
        }
    }
    Ok(PrEvidence {
        generated_at: api.generated_at,
        window_days: api.window_days,
        attribution_stale: api.evidence.attribution_stale,
        attributed_at: api.evidence.attributed_at,
        machines,
        by_machine,
    })
}

/// Reads `GET <base>/api/pr-evidence`. Anything but HTTP 200 with a `pr-evidence-api/1` body is
/// an error that names its cause.
pub async fn read_pr_evidence(client: &reqwest::Client, base: &str) -> Result<PrEvidence, SlopalyticsError> {
    let url = format!("{}/api/pr-evidence", base.trim_end_matches('/'));
    let response = client
        .get(&url)
        .timeout(SLOPALYTICS_TIMEOUT)
        .send()
        .await
        .map_err(request_error)?;
    let status = response.status();
    if status != reqwest::StatusCode::OK {
        return Err(SlopalyticsError::Status(status.as_u16()));
    }
    let body = response.bytes().await.map_err(request_error)?;
    parse_pr_evidence(&body)
}

/// A timeout, or the request error with each cause in its chain.
fn request_error(error: reqwest::Error) -> SlopalyticsError {
    if error.is_timeout() {
        return SlopalyticsError::TimedOut;
    }
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    SlopalyticsError::Unreachable(text)
}

/// What `cirro --version` gave on a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum CirroFact {
    Installed(String),
    NotInstalled,
    /// It ran and failed, with its output.
    Failed(String),
    /// It ran past the check's limit and was stopped.
    TimedOut,
    /// The check's output had no Cirro line.
    NotReported,
}

/// The Cirro part of the row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum CirroView {
    Installed {
        version: String,
    },
    NotInstalled,
    /// The read failed, so whether Cirro is there is unknown.
    Unread {
        reason: String,
    },
    /// No read has finished yet.
    Pending,
}

/// The evidence part of the row, from Slopalytics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RecordingEvidence {
    /// The inventory host has no `slopalytics` key.
    NotLinked,
    /// No Slopalytics read has finished yet.
    Pending,
    /// The latest read failed. It shows no numbers, not even older ones.
    Down {
        reason: String,
        since: DateTime<Utc>,
        /// When Slopalytics last answered, if it has since launch.
        last_good_at: Option<DateTime<Utc>>,
    },
    Current {
        machine: SlopalyticsMachine,
        generated_at: DateTime<Utc>,
        /// This machine's usage report is missing or older than two hours.
        scan_stale: bool,
        /// Attribution to machines is missing or older than two hours.
        attribution_stale: bool,
        scanned_at: Option<DateTime<Utc>>,
        last_attempt: Option<Attempt>,
        window_days: u32,
        proof: ProofView,
    },
}

/// The machine's attributed UI pull requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProofView {
    NoUiPrs,
    Counts {
        ui_prs: u32,
        with_proof: u32,
        unverified: u32,
        /// "N of M UI PRs with proof (K unverified)".
        summary: String,
        /// Whole percent, rounded down so it shows 100% only when every UI PR has proof.
        rate: String,
    },
}

/// A machine's Recording row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct RecordingView {
    pub cirro: CirroView,
    pub evidence: RecordingEvidence,
}

/// The latest Cirro read: `None` before the first read, `Err` with why the latest read failed.
pub type CirroRead<'a> = Option<Result<&'a CirroFact, &'a str>>;

/// The Recording row for the machine Slopalytics knows as `machine`, at `now`.
pub fn recording_view(
    machine: Option<SlopalyticsMachine>,
    api: &Polled<PrEvidence>,
    cirro: CirroRead<'_>,
    now: DateTime<Utc>,
) -> RecordingView {
    RecordingView {
        cirro: cirro_view(cirro),
        evidence: evidence_view(machine, api, now),
    }
}

/// Missing, or older than [`STALE_AFTER`] at `now`.
fn older_than_limit(at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    at.is_none_or(|at| now - at > STALE_AFTER)
}

fn cirro_view(cirro: CirroRead<'_>) -> CirroView {
    match cirro {
        None => CirroView::Pending,
        Some(Err(reason)) => CirroView::Unread { reason: reason.into() },
        Some(Ok(CirroFact::Installed(version))) => CirroView::Installed {
            version: version.clone(),
        },
        Some(Ok(CirroFact::NotInstalled)) => CirroView::NotInstalled,
        Some(Ok(CirroFact::Failed(output))) => CirroView::Unread {
            reason: if output.is_empty() {
                "`cirro --version` failed without output.".into()
            } else {
                format!("`cirro --version` failed: {output}")
            },
        },
        Some(Ok(CirroFact::TimedOut)) => CirroView::Unread {
            reason: "`cirro --version` didn't finish within 5 seconds.".into(),
        },
        Some(Ok(CirroFact::NotReported)) => CirroView::Unread {
            reason: "The machine check didn't report Cirro.".into(),
        },
    }
}

fn evidence_view(
    machine: Option<SlopalyticsMachine>,
    api: &Polled<PrEvidence>,
    now: DateTime<Utc>,
) -> RecordingEvidence {
    let Some(machine) = machine else {
        return RecordingEvidence::NotLinked;
    };
    if let Some(error) = api.error() {
        return RecordingEvidence::Down {
            reason: error.value.clone(),
            since: error.at,
            last_good_at: api.last_good().map(|r| r.at),
        };
    }
    let Some(read) = api.current() else {
        return RecordingEvidence::Pending;
    };
    let evidence = &read.value;
    let report = evidence.machine(machine);
    RecordingEvidence::Current {
        machine,
        generated_at: evidence.generated_at,
        // The API's flags hold at its generatedAt. Aging them here too keeps an old read, or a
        // body a cache kept, from showing as current.
        scan_stale: report.stale || older_than_limit(report.scanned_at, now),
        attribution_stale: evidence.attribution_stale || older_than_limit(evidence.attributed_at, now),
        scanned_at: report.scanned_at,
        last_attempt: report.last_attempt.clone(),
        window_days: evidence.window_days,
        proof: evidence.proof(machine).map_or(ProofView::NoUiPrs, proof_view),
    }
}

fn proof_view(counts: ProofCounts) -> ProofView {
    let ProofCounts {
        ui_prs,
        with_proof,
        unverified,
    } = counts;
    if ui_prs == 0 {
        return ProofView::NoUiPrs;
    }
    let noun = if ui_prs == 1 { "UI PR" } else { "UI PRs" };
    ProofView::Counts {
        ui_prs,
        with_proof,
        unverified,
        summary: format!("{with_proof} of {ui_prs} {noun} with proof ({unverified} unverified)"),
        rate: format!("{}%", u64::from(with_proof) * 100 / u64::from(ui_prs)),
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
