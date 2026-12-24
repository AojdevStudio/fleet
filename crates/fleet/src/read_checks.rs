//! The last saved health and drift answer, for the app's Overview.
//!
//! `integrations/read-checks` asks the machines and prints one `fleet-read-answer/v1` document. A
//! person saves it beside the inventory. This module only reads that file: it asks no machine,
//! starts no check and never uses SSH. The app shows how old each result is.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// The saved answer's name, in the inventory's folder.
pub const FILE_NAME: &str = "fleet-read.json";
const SCHEMA: &str = "fleet-read-answer/v1";

/// What one check said, in the same words for both checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetCheckState")]
#[serde(rename_all = "camelCase")]
pub enum CheckState {
    /// `healthy` or `match`: it covered everything and found nothing.
    Clean,
    /// `fault` or `drift`.
    Found,
    /// The configuration check found no drift, and some facts could not be read. Not a match.
    PartlyRead,
    Unknown,
    /// Already too old when the answer was built.
    Stale,
    Denied,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetCheckResult")]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub state: CheckState,
    /// The findings, or why there is no answer. Empty when clean.
    pub detail: String,
    /// When the check ended. For a machine that gave no result, when it was asked, or else when the
    /// answer was built.
    pub at: DateTime<Utc>,
    /// Facts the check could not read.
    pub unread: u32,
}

/// One machine's results, under the name the check plan gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetMachineChecks")]
#[serde(rename_all = "camelCase")]
pub struct MachineChecks {
    pub name: String,
    /// `None` when the plan has no such check.
    pub health: Option<CheckResult>,
    pub config: Option<CheckResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetChecks")]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ChecksView {
    /// No answer is saved at `path`.
    Missing { path: String },
    Read {
        path: String,
        /// When the answer was built.
        at: DateTime<Utc>,
        machines: Vec<MachineChecks>,
    },
}

/// The view, and the settings it was read under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetChecksRead")]
#[serde(rename_all = "camelCase")]
pub struct ChecksRead {
    /// [`crate::model::FleetView::settings_revision`] at the read.
    pub settings_revision: u32,
    pub view: ChecksView,
}

/// The fields the app uses. The file also holds receipts and routes, which stay in the file.
#[derive(Deserialize)]
struct Answer {
    schema: String,
    at: DateTime<Utc>,
    machines: BTreeMap<String, Rows>,
}

#[derive(Deserialize)]
struct Rows {
    health: Option<Row>,
    config: Option<Row>,
}

#[derive(Deserialize)]
struct Row {
    state: String,
    #[serde(default)]
    detail: String,
    at: Option<DateTime<Utc>>,
    asked: Option<DateTime<Utc>>,
    #[serde(default)]
    unread: u32,
    #[serde(default)]
    only_unread: bool,
}

#[derive(Clone, Copy)]
enum Check {
    Health,
    Config,
}

impl Row {
    fn state(&self, check: Check) -> Option<CheckState> {
        Some(match (check, self.state.as_str()) {
            (Check::Health, "healthy") | (Check::Config, "match") => CheckState::Clean,
            (Check::Health, "fault") | (Check::Config, "drift") => CheckState::Found,
            (Check::Config, "unknown") if self.only_unread && self.unread > 0 => CheckState::PartlyRead,
            (_, "unknown") => CheckState::Unknown,
            (_, "stale") => CheckState::Stale,
            (_, "denied") => CheckState::Denied,
            (_, "unavailable") => CheckState::Unavailable,
            _ => return None,
        })
    }

    fn result(self, check: Check, machine: &str, answered: DateTime<Utc>) -> Result<CheckResult, String> {
        let state = self
            .state(check)
            .ok_or_else(|| format!("{machine} has a state that this version of Fleet doesn't know."))?;
        // A clean result read everything and says when it ended. Anything less is not proof of health.
        if state == CheckState::Clean && (self.unread > 0 || self.only_unread || self.at.is_none()) {
            return Ok(CheckResult {
                state: CheckState::Unknown,
                detail: "the saved result contradicts itself".into(),
                at: self.at.unwrap_or(answered),
                unread: self.unread,
            });
        }
        Ok(CheckResult {
            state,
            detail: self.detail,
            at: self.at.or(self.asked).unwrap_or(answered),
            unread: self.unread,
        })
    }
}

/// When the answer was built, and each machine's results by name.
///
/// # Errors
///
/// A sentence when the text is not a whole `fleet-read-answer/v1` document.
pub fn parse(text: &str) -> Result<(DateTime<Utc>, Vec<MachineChecks>), String> {
    let answer: Answer =
        serde_json::from_str(text).map_err(|e| format!("it isn't a complete {SCHEMA} answer (line {}).", e.line()))?;
    if answer.schema != SCHEMA {
        return Err(format!("it isn't a {SCHEMA} answer."));
    }
    let at = answer.at;
    let machines = answer
        .machines
        .into_iter()
        .map(|(name, rows)| {
            let health = rows.health.map(|r| r.result(Check::Health, &name, at)).transpose()?;
            let config = rows.config.map(|r| r.result(Check::Config, &name, at)).transpose()?;
            Ok(MachineChecks { name, health, config })
        })
        .collect::<Result<_, String>>()?;
    Ok((at, machines))
}

/// Reads the saved answer.
///
/// # Errors
///
/// A sentence when the file is there and can't be used.
pub fn read_view(path: &Path) -> Result<ChecksView, String> {
    let shown = path.display().to_string();
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let (at, machines) = parse(&text).map_err(|e| format!("{shown} can't be used: {e}"))?;
            Ok(ChecksView::Read {
                path: shown,
                at,
                machines,
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ChecksView::Missing { path: shown }),
        Err(e) => Err(format!("{shown} couldn't be read: {e}")),
    }
}

#[cfg(test)]
#[path = "read_checks_tests.rs"]
mod tests;
