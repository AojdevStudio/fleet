//! One transaction checks and holds a T3 slot. Only a new reservation returns a launch target.
//! The board reads what the broker recorded, in one snapshot, and never writes.
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    Json,
    extract::{Query, State},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{ApiError, App};
use crate::core::Fence;
use crate::core::board::{Board, Limit, Stored};
use crate::core::threads::{
    Decision, HoldGrant, Holds, IntermediateCandidate, MAX_HOLD_TTL_MS, Record, RecordedPolicyLimits, Reply, Request,
    ThreadPolicy, Transition, Verdict,
};

#[derive(Debug)]
pub(super) struct Broker {
    pub policy: ThreadPolicy,
    pub stale_ms: u64,
}

pub(super) async fn handle(
    State(app): State<Arc<App>>,
    Json(request): Json<Request>,
) -> Result<Json<Response>, ApiError> {
    tokio::task::spawn_blocking(move || {
        let broker = app
            .threads
            .as_ref()
            .ok_or_else(|| ApiError::bad_request("Thread routing is disabled."))?;
        broker.apply(&app.data.join("threads.sqlite3"), &request).map(Json)
    })
    .await
    .map_err(anyhow::Error::from)?
}

#[derive(Debug, Deserialize)]
pub(super) struct BoardQuery {
    limit: Option<u32>,
}

/// The policy, every hold, the totals and the newest requests. Reads only.
pub(super) async fn board(
    State(app): State<Arc<App>>,
    Query(query): Query<BoardQuery>,
) -> Result<Json<Board>, ApiError> {
    let limit = query
        .limit
        .map_or(Ok(Limit::default()), Limit::try_from)
        .map_err(ApiError::bad_request)?;
    tokio::task::spawn_blocking(move || {
        let broker = app
            .threads
            .as_ref()
            .ok_or_else(|| ApiError::bad_request("Thread routing is disabled."))?;
        broker.board(&app.data.join("threads.sqlite3"), limit, now_ms).map(Json)
    })
    .await
    .map_err(anyhow::Error::from)?
}

pub(super) fn now_ms() -> Result<u64, ApiError> {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(anyhow::Error::from)?;
    Ok(u64::try_from(since.as_millis()).map_err(anyhow::Error::from)?)
}

impl From<rusqlite::Error> for ApiError {
    fn from(error: rusqlite::Error) -> Self {
        Self::from(anyhow::Error::from(error))
    }
}

#[derive(Debug, Serialize)]
pub(super) struct Response {
    key: String,
    #[serde(flatten)]
    reply: Reply,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence: Option<Value>,
}

pub(super) fn to_sql_u64(value: u64) -> Result<i64, ApiError> {
    Ok(i64::try_from(value).map_err(anyhow::Error::from)?)
}

pub(super) fn from_sql_opt_u64(value: Option<i64>, col: usize) -> rusqlite::Result<Option<u64>> {
    value
        .map(|v| u64::try_from(v).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(col, v)))
        .transpose()
}

pub(super) fn table_columns(tx: &rusqlite::Transaction<'_>, table: &str) -> rusqlite::Result<BTreeSet<String>> {
    tx.prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect()
}

pub(super) struct ParsedIntermediateEvidence {
    pub ttl: Result<NonZeroU64, String>,
    pub held: Option<BTreeMap<String, u32>>,
    pub limits: Option<RecordedPolicyLimits>,
}

/// Parses an intermediate (`ebd5116`) hold's recorded `evidence` JSON to extract the original
/// `policy.hold_ttl_ms`, the grant-time `held` counts, and the grant-time policy limits.
/// Returns `Err` for `ttl` whenever `evidence` is not strict JSON or lacks a valid
/// integer `policy.hold_ttl_ms` in `1..=MAX_HOLD_TTL_MS`.
pub(super) fn parse_intermediate_evidence(raw: Option<&str>) -> ParsedIntermediateEvidence {
    let Some(raw) = raw else {
        return ParsedIntermediateEvidence {
            ttl: Err("missing evidence text".to_owned()),
            held: None,
            limits: None,
        };
    };
    let parsed: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            return ParsedIntermediateEvidence {
                ttl: Err(format!("evidence is not valid JSON: {e}")),
                held: None,
                limits: None,
            };
        }
    };
    let ttl = match parsed.get("policy").and_then(|p| p.get("hold_ttl_ms")) {
        Some(Value::Number(n)) => match n.as_u64() {
            Some(v) if (1..=MAX_HOLD_TTL_MS).contains(&v) => {
                NonZeroU64::new(v).ok_or_else(|| "policy.hold_ttl_ms must be non-zero".to_owned())
            }
            Some(v) => Err(format!("policy.hold_ttl_ms {v} is outside 1..={MAX_HOLD_TTL_MS}")),
            None => Err("policy.hold_ttl_ms is not an unsigned integer".to_owned()),
        },
        Some(_) => Err("policy.hold_ttl_ms is not an integer".to_owned()),
        None => Err("evidence lacks policy.hold_ttl_ms".to_owned()),
    };
    let held = parsed
        .get("held")
        .and_then(|v| serde_json::from_value::<BTreeMap<String, u32>>(v.clone()).ok());
    let limits = parsed.get("policy").and_then(parse_recorded_policy_limits);
    ParsedIntermediateEvidence { ttl, held, limits }
}

fn parse_recorded_policy_limits(policy: &Value) -> Option<RecordedPolicyLimits> {
    let obj = policy.as_object()?;
    let mut limits = RecordedPolicyLimits::default();
    let mut found_any = false;
    if let Some(hosts) = obj.get("hosts").and_then(Value::as_object) {
        for (host_name, host_val) in hosts {
            let Some(host_obj) = host_val.as_object() else {
                continue;
            };
            let mut env_names = BTreeSet::new();
            if let Some(envs) = host_obj.get("environments").and_then(Value::as_object) {
                for (env_name, env_val) in envs {
                    env_names.insert(env_name.clone());
                    if let Some(lim) = env_val
                        .get("limit")
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                    {
                        limits.env_limits.insert(env_name.clone(), lim);
                        found_any = true;
                    }
                }
            }
            if let Some(lim) = host_obj
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            {
                limits.host_limits.insert(host_name.clone(), (lim, env_names));
                found_any = true;
            }
        }
    }
    if let Some(providers) = obj.get("providers").and_then(Value::as_object) {
        for (prov_name, prov_val) in providers {
            if let Some(lim) = prov_val.as_u64().and_then(|v| u32::try_from(v).ok()) {
                limits.provider_limits.insert(prov_name.clone(), lim);
                found_any = true;
            }
        }
    }
    found_any.then_some(limits)
}

/// Ensures the `requests` table has all hold-lease columns and backfills any live hold whose
/// lease metadata is missing — including rows inserted by an older binary after a downgrade.
///
/// Safe rule for pre-migration / downgraded holds:
/// - Shape 1 (pre-lease, `granted_ms IS NULL` and `expires_at_ms IS NULL`): treated as granted at
///   `now` with `expires_at_ms = now + hold_ttl_ms`, so it is never expired instantly.
/// - Shape 2 (intermediate `ebd5116`, `granted_ms IS NOT NULL` and `expires_at_ms IS NULL`):
///   uses the exact original deadline derived from the row's own recorded `evidence.policy.hold_ttl_ms`
///   (supplied in `intermediate_deadlines`), never the current `hold_ttl_ms`.
/// - Shape 3 (current, `expires_at_ms IS NOT NULL`): preserves its stored `expires_at_ms`.
/// - Any live hold missing `fence` receives a strictly increasing fence in deterministic key order.
fn migrate_requests(
    tx: &rusqlite::Transaction<'_>,
    now: u64,
    hold_ttl_ms: NonZeroU64,
    intermediate_deadlines: &BTreeMap<String, u64>,
) -> Result<(), ApiError> {
    let columns = table_columns(tx, "requests")?;
    for (col, ddl) in [
        ("granted_ms", "ALTER TABLE requests ADD COLUMN granted_ms INTEGER"),
        ("expires_at_ms", "ALTER TABLE requests ADD COLUMN expires_at_ms INTEGER"),
        ("fence", "ALTER TABLE requests ADD COLUMN fence INTEGER"),
        ("expired_ms", "ALTER TABLE requests ADD COLUMN expired_ms INTEGER"),
    ] {
        if !columns.contains(col) {
            tx.execute_batch(ddl)?;
        }
    }
    let mut max_fence = from_sql_opt_u64(
        tx.query_row("SELECT MAX(fence) FROM requests", [], |r| r.get::<_, Option<i64>>(0))?,
        0,
    )?
    .unwrap_or(0);
    struct BackfillRow {
        key: String,
        granted_ms: Option<u64>,
        expires_at_ms: Option<u64>,
        fence: Option<u64>,
    }
    let rows: Vec<BackfillRow> = {
        let mut stmt = tx.prepare(
            "SELECT key, granted_ms, expires_at_ms, fence FROM requests
             WHERE environment IS NOT NULL
               AND child IS NULL
               AND expired_ms IS NULL
               AND NOT EXISTS (SELECT 1 FROM withdrawn WHERE withdrawn.key=requests.key)
               AND (granted_ms IS NULL OR expires_at_ms IS NULL OR fence IS NULL)
             ORDER BY key",
        )?;
        stmt.query_map([], |r| {
            Ok(BackfillRow {
                key: r.get(0)?,
                granted_ms: from_sql_opt_u64(r.get(1)?, 1)?,
                expires_at_ms: from_sql_opt_u64(r.get(2)?, 2)?,
                fence: from_sql_opt_u64(r.get(3)?, 3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    for row in rows {
        let (granted, expires_at) = match (row.granted_ms, row.expires_at_ms) {
            (Some(g), Some(e)) => (g, e),
            (None, Some(e)) => (now, e),
            (Some(g), None) => {
                let Some(&resolved) = intermediate_deadlines.get(&row.key) else {
                    return Err(ApiError::conflict(format!(
                        "Intermediate hold '{}' lacks a resolved original deadline; run offline reconciliation.",
                        row.key
                    )));
                };
                (g, resolved)
            }
            (None, None) => (now, now.saturating_add(hold_ttl_ms.get())),
        };
        let assigned_fence = match row.fence {
            Some(existing) => existing,
            None => {
                max_fence = max_fence.saturating_add(1);
                max_fence
            }
        };
        tx.execute(
            "UPDATE requests
             SET granted_ms=?1, expires_at_ms=?2, fence=?3
             WHERE key=?4",
            params![
                to_sql_u64(granted)?,
                to_sql_u64(expires_at)?,
                to_sql_u64(assigned_fence)?,
                row.key
            ],
        )?;
    }
    Ok(())
}

impl Broker {
    fn apply(&self, path: &Path, request: &Request) -> Result<Response, ApiError> {
        self.apply_with_clock(path, request, now_ms)
    }

    #[cfg(test)]
    fn apply_at(&self, path: &Path, request: &Request, now: u64) -> Result<Response, ApiError> {
        self.apply_with_clock(path, request, || Ok(now))
    }

    fn apply_with_clock(
        &self,
        path: &Path,
        request: &Request,
        mut clock: impl FnMut() -> Result<u64, ApiError>,
    ) -> Result<Response, ApiError> {
        let key = request.key();
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Read the clock only after the immediate write lock is held.
        let wall_now = clock()?;
        let tables: BTreeSet<String> = tx
            .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let has_requests = tables.contains("requests");
        let has_withdrawn = tables.contains("withdrawn");
        let has_local = tables.contains("ran_locally");
        let has_clock = tables.contains("broker_clock");
        let high_water_ms = if has_clock {
            from_sql_opt_u64(
                tx.query_row("SELECT high_water_ms FROM broker_clock WHERE id=1", [], |r| {
                    r.get::<_, Option<i64>>(0)
                })
                .optional()?
                .flatten(),
                0,
            )?
            .unwrap_or(0)
        } else {
            0
        };
        let now = wall_now.max(high_water_ms);
        let clock_skew_ms = high_water_ms.saturating_sub(wall_now);
        let skew_exceeded = self.policy.clock_skew_exceeded(clock_skew_ms);
        if skew_exceeded {
            tracing::warn!(
                clock_skew_ms,
                high_water_ms,
                wall_now_ms = wall_now,
                max_clock_skew_ms = self.policy.max_clock_skew_ms.get(),
                "broker clock high-water mark exceeds wall clock beyond max_clock_skew_ms; refusing new grants until reconciled with `fleet thread-store reset-clock`"
            );
        }

        let mut holds = Holds::default();
        let mut expired_now: Vec<String> = Vec::new();
        let mut resolved_intermediate_deadlines: BTreeMap<String, u64> = BTreeMap::new();
        let mut unmigrated_fences: u64 = 0;
        let (record, owner, last_fence) = if has_requests {
            let columns = table_columns(&tx, "requests")?;
            let has_granted = columns.contains("granted_ms");
            let has_expires_at = columns.contains("expires_at_ms");
            let has_fence = columns.contains("fence");
            let has_expired = columns.contains("expired_ms");
            let granted_col = if has_granted { "granted_ms" } else { "NULL" };
            let expires_at_col = if has_expires_at { "expires_at_ms" } else { "NULL" };
            let fence_col = if has_fence { "fence" } else { "NULL" };
            let expired_col = if has_expired { "expired_ms" } else { "NULL" };
            let withdrawn_expr = if has_withdrawn {
                "EXISTS(SELECT 1 FROM withdrawn WHERE key=?1)"
            } else {
                "0"
            };
            let withdrawn_join = if has_withdrawn {
                "AND NOT EXISTS (SELECT 1 FROM withdrawn WHERE withdrawn.key=requests.key)"
            } else {
                ""
            };
            let ran_locally = if has_local {
                "(SELECT environment FROM ran_locally WHERE key=?1)"
            } else {
                "NULL"
            };
            let mut record = tx
                .query_row(
                    &format!(
                        "SELECT project,model,environment,child,{withdrawn_expr},
                        {ran_locally},{granted_col},{expires_at_col},{fence_col},{expired_col}
                        FROM requests WHERE key=?1"
                    ),
                    [key],
                    |r| {
                        Ok(Record {
                            project: r.get(0)?,
                            model: r.get(1)?,
                            environment: r.get(2)?,
                            child: r.get(3)?,
                            withdrawn: r.get(4)?,
                            ran_locally: r.get(5)?,
                            granted_ms: from_sql_opt_u64(r.get(6)?, 6)?,
                            expires_at_ms: from_sql_opt_u64(r.get(7)?, 7)?,
                            intermediate_expires_at_ms: None,
                            fence: from_sql_opt_u64(r.get(8)?, 8)?.map(Fence),
                            expired_ms: from_sql_opt_u64(r.get(9)?, 9)?,
                        })
                    },
                )
                .optional()?;
            let owner = if let Request::Finish { child, .. } = request {
                tx.query_row("SELECT key FROM requests WHERE child=?1", [child], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
            } else {
                None
            };
            let max_known_granted_ms = if has_granted {
                from_sql_opt_u64(
                    tx.query_row("SELECT MAX(granted_ms) FROM requests", [], |r| {
                        r.get::<_, Option<i64>>(0)
                    })?,
                    0,
                )?
            } else {
                None
            };
            let expired_filter = if has_expired { "AND expired_ms IS NULL" } else { "" };
            let raw_candidates: Vec<(String, Record, Option<String>)> = {
                let mut query = tx.prepare(&format!(
                    "SELECT key, project, model, environment, {granted_col}, {expires_at_col}, {fence_col},
                        CASE WHEN ({granted_col}) IS NOT NULL AND ({expires_at_col}) IS NULL THEN evidence ELSE NULL END
                     FROM requests
                     WHERE environment IS NOT NULL AND child IS NULL
                       {withdrawn_join}
                       {expired_filter}"
                ))?;
                let rows = query.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        Record {
                            project: r.get(1)?,
                            model: r.get(2)?,
                            environment: r.get(3)?,
                            child: None,
                            withdrawn: false,
                            ran_locally: None,
                            granted_ms: from_sql_opt_u64(r.get(4)?, 4)?,
                            expires_at_ms: from_sql_opt_u64(r.get(5)?, 5)?,
                            intermediate_expires_at_ms: None,
                            fence: from_sql_opt_u64(r.get(6)?, 6)?.map(Fence),
                            expired_ms: None,
                        },
                        r.get::<_, Option<String>>(7)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let mut audit_candidates = Vec::with_capacity(raw_candidates.len());
            let mut candidates = Vec::with_capacity(raw_candidates.len());
            for (cand_key, mut candidate, raw_evidence) in raw_candidates {
                let env = candidate.environment.clone().unwrap_or_default();
                let (evidence_ttl, recorded_held, recorded_limits) =
                    if let (Some(g), None) = (candidate.granted_ms, candidate.expires_at_ms) {
                        let parsed = parse_intermediate_evidence(raw_evidence.as_deref());
                        if let Ok(ttl) = &parsed.ttl {
                            let resolved = g.saturating_add(ttl.get());
                            candidate.intermediate_expires_at_ms = Some(resolved);
                            resolved_intermediate_deadlines.insert(cand_key.clone(), resolved);
                        }
                        (Some(parsed.ttl), parsed.held, parsed.limits)
                    } else {
                        (None, None, None)
                    };
                audit_candidates.push(IntermediateCandidate {
                    key: cand_key.clone(),
                    environment: env,
                    model: candidate.model.clone(),
                    granted_ms: candidate.granted_ms,
                    expires_at_ms: candidate.expires_at_ms,
                    fence: candidate.fence,
                    evidence_ttl,
                    recorded_held,
                    recorded_limits,
                });
                candidates.push((cand_key, candidate));
            }
            let audit = self
                .policy
                .audit_intermediate_holds(&audit_candidates, now, max_known_granted_ms);
            if audit.has_conflicts() {
                return Err(ApiError::conflict(audit.format_error()));
            }
            if let Some(ref mut rec) = record
                && rec.environment.is_some()
                && rec.child.is_none()
                && !rec.withdrawn
                && rec.expired_ms.is_none()
                && rec.granted_ms.is_some()
                && rec.expires_at_ms.is_none()
            {
                rec.intermediate_expires_at_ms = resolved_intermediate_deadlines.get(key).copied();
            }
            for (cand_key, candidate) in candidates {
                if candidate.fence.is_none() {
                    unmigrated_fences = unmigrated_fences.saturating_add(1);
                }
                if candidate.needs_durable_expiry(now) {
                    expired_now.push(cand_key);
                } else {
                    holds.record_at(&candidate, now);
                }
            }
            let max_stored_fence = if has_fence {
                from_sql_opt_u64(
                    tx.query_row("SELECT MAX(fence) FROM requests", [], |r| r.get::<_, Option<i64>>(0))?,
                    0,
                )?
                .unwrap_or(0)
            } else {
                0
            };
            (record, owner, Fence(max_stored_fence.saturating_add(unmigrated_fences)))
        } else {
            (None, None, Fence(0))
        };

        let already_finished_child = record.as_ref().and_then(|r| r.child.clone());
        let transition = self
            .policy
            .transition(
                request,
                record,
                owner.as_deref(),
                &holds,
                last_fence,
                now,
                self.stale_ms,
                clock_skew_ms,
            )
            .map_err(ApiError::bad_request)?;

        let skew_note = skew_exceeded.then(|| {
            json!({
                "high_water_ms": high_water_ms,
                "wall_now_ms": wall_now,
                "skew_ms": clock_skew_ms,
                "max_clock_skew_ms": self.policy.max_clock_skew_ms.get(),
                "reason": "Broker clock high-water mark exceeds wall clock by more than max_clock_skew_ms; refusing new grants until reconciled with `fleet thread-store reset-clock`."
            })
        });
        let evidence_of = |decision: &Decision| {
            let mut evidence = json!({
                "request": request, "policy": self.policy, "held": holds.environments,
                "now": now, "stale_ms": self.stale_ms, "decision": decision
            });
            if !self.policy.providers.is_empty() {
                evidence["provider_held"] = json!(holds.providers);
            }
            if let Some(note) = &skew_note {
                evidence["clock_skew"] = note.clone();
            }
            evidence.to_string()
        };
        let prepare_write = || -> Result<(), ApiError> {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS requests (
                    key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
                    environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL,
                    granted_ms INTEGER, expires_at_ms INTEGER, fence INTEGER, expired_ms INTEGER
                );
                CREATE TABLE IF NOT EXISTS withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));
                CREATE TABLE IF NOT EXISTS broker_clock (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    high_water_ms INTEGER NOT NULL
                );",
            )?;
            migrate_requests(&tx, now, self.policy.hold_ttl_ms, &resolved_intermediate_deadlines)?;
            let now_sql = to_sql_u64(now)?;
            for expired_key in &expired_now {
                tx.execute(
                    "UPDATE requests SET expired_ms=COALESCE(expired_ms, ?1) WHERE key=?2",
                    params![now_sql, expired_key],
                )?;
            }
            tx.execute(
                "INSERT INTO broker_clock (id, high_water_ms) VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET high_water_ms=MAX(high_water_ms, excluded.high_water_ms)",
                [now_sql],
            )?;
            Ok(())
        };
        let save = |project: &str,
                    model: &str,
                    environment: Option<&str>,
                    grant: Option<HoldGrant>,
                    evidence: String|
         -> Result<usize, ApiError> {
            let granted_ms = grant.map(|g| to_sql_u64(g.granted_ms)).transpose()?;
            let expires_at_ms = grant.map(|g| to_sql_u64(g.expires_at_ms)).transpose()?;
            let fence = grant.map(|g| to_sql_u64(g.fence.0)).transpose()?;
            Ok(tx.execute(
                "INSERT INTO requests (key,project,model,environment,evidence,granted_ms,expires_at_ms,fence,expired_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,NULL)
                 ON CONFLICT(key) DO UPDATE SET
                     environment=excluded.environment,
                     evidence=excluded.evidence,
                     granted_ms=excluded.granted_ms,
                     expires_at_ms=excluded.expires_at_ms,
                     fence=excluded.fence,
                     expired_ms=NULL",
                params![key, project, model, environment, evidence, granted_ms, expires_at_ms, fence],
            )?)
        };

        let mut wrote = false;
        let mut skew_refused_grant = false;
        let reply = match transition {
            Transition::Read(reply) => reply,
            Transition::Expire(reply) => {
                prepare_write()?;
                wrote = true;
                reply
            }
            Transition::Withdraw => {
                prepare_write()?;
                tx.execute("INSERT INTO withdrawn (key) VALUES (?1)", [key])?;
                wrote = true;
                Reply::Withdrawn
            }
            Transition::Release { environment, child } => {
                if already_finished_child.as_deref() != Some(child) {
                    prepare_write()?;
                    tx.execute("UPDATE requests SET child=?1 WHERE key=?2", params![child, key])?;
                    wrote = true;
                }
                Reply::Finished {
                    environment,
                    child: child.to_owned(),
                }
            }
            Transition::Save {
                project,
                model,
                decision,
                grant,
            } => {
                prepare_write()?;
                let environment = decision.target.as_ref().map(|t| t.environment_id.as_str());
                save(project, model, environment, grant, evidence_of(&decision))?;
                wrote = true;
                match (decision.target, grant) {
                    (Some(target), Some(grant)) => Reply::Launch {
                        target,
                        fence: grant.fence,
                        verdicts: decision.verdicts,
                    },
                    _ => {
                        skew_refused_grant = skew_exceeded;
                        Reply::Waiting {
                            verdicts: decision.verdicts,
                        }
                    }
                }
            }
            Transition::Local {
                project,
                model,
                environment,
                decision,
            } => {
                prepare_write()?;
                save(project, model, None, None, evidence_of(&decision))?;
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS ran_locally (
                    key TEXT PRIMARY KEY REFERENCES requests(key), environment TEXT NOT NULL
                )",
                )?;
                tx.execute(
                    "INSERT INTO ran_locally (key,environment) VALUES (?1,?2)",
                    [key, environment],
                )?;
                wrote = true;
                skew_refused_grant = skew_exceeded;
                Reply::RanLocally {
                    environment: environment.to_owned(),
                }
            }
        };
        let evidence = if matches!(request, Request::Status { .. }) {
            let raw: String = tx.query_row("SELECT evidence FROM requests WHERE key=?1", [key], |r| r.get(0))?;
            Some(serde_json::from_str(&raw).map_err(anyhow::Error::from)?)
        } else if skew_refused_grant {
            skew_note.map(|note| json!({ "clock_skew": note }))
        } else {
            None
        };
        if wrote {
            tx.commit()?;
        }
        Ok(Response {
            key: key.to_owned(),
            reply,
            evidence,
        })
    }

    /// Reads the store in one snapshot and never writes it. `clock` is the broker's clock. A board
    /// with records takes its time only from [`snapshot`], with the snapshot open.
    fn board(
        &self,
        path: &Path,
        limit: Limit,
        mut clock: impl FnMut() -> Result<u64, ApiError>,
    ) -> Result<Board, ApiError> {
        // The first reservation creates the store in the data folder. So only a store confirmed
        // missing from a data folder that is there is the first run. Any other failure to look,
        // such as a folder the broker can't enter or one that vanished, is an error.
        let unreadable = |e: std::io::Error| {
            anyhow::Error::from(e).context(format!("Fleet could not read the thread store {}.", path.display()))
        };
        match std::fs::metadata(path) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let folder = path.parent().unwrap_or(path);
                match std::fs::metadata(folder) {
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => {
                        return Err(anyhow::anyhow!("The data folder {} is not a folder.", folder.display()).into());
                    }
                    Err(e) => return Err(unreadable(e).into()),
                }
                let now_ms = clock()?;
                // A first reserve may have created the store since the look above, with a record
                // decided before `now_ms`. Then the store is read through its snapshot.
                match std::fs::metadata(path) {
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(Board::build(self.policy.clone(), now_ms, 0, Vec::new(), limit));
                    }
                    Err(e) => return Err(unreadable(e).into()),
                }
            }
            Err(e) => return Err(unreadable(e).into()),
        }
        // The store's read lock ends when `snapshot` returns. Parsing and sorting run after.
        let SnapshotData {
            now_ms,
            wall_now_ms,
            high_water_ms,
            clock_skew_ms,
            max_known_granted_ms,
            rows,
        } = snapshot(path, &mut clock)?;
        if self.policy.clock_skew_exceeded(clock_skew_ms) {
            tracing::warn!(
                clock_skew_ms,
                high_water_ms,
                wall_now_ms,
                max_clock_skew_ms = self.policy.max_clock_skew_ms.get(),
                "broker clock high-water mark exceeds wall clock beyond max_clock_skew_ms; run `fleet thread-store reset-clock` offline to inspect and recover"
            );
        }
        let mut audit_candidates = Vec::new();
        let mut stored = Vec::with_capacity(rows.len());
        for (key, mut record, decided_ms, verdicts, intermediate_evidence) in rows {
            if record.environment.is_some()
                && record.child.is_none()
                && !record.withdrawn
                && record.expired_ms.is_none()
            {
                let (evidence_ttl, recorded_held, recorded_limits) =
                    if let (Some(g), None) = (record.granted_ms, record.expires_at_ms) {
                        let parsed = parse_intermediate_evidence(intermediate_evidence.as_deref());
                        if let Ok(ttl) = &parsed.ttl {
                            record.intermediate_expires_at_ms = Some(g.saturating_add(ttl.get()));
                        }
                        (Some(parsed.ttl), parsed.held, parsed.limits)
                    } else {
                        (None, None, None)
                    };
                audit_candidates.push(IntermediateCandidate {
                    key: key.clone(),
                    environment: record.environment.clone().unwrap_or_default(),
                    model: record.model.clone(),
                    granted_ms: record.granted_ms,
                    expires_at_ms: record.expires_at_ms,
                    fence: record.fence,
                    evidence_ttl,
                    recorded_held,
                    recorded_limits,
                });
            }
            // Each value is JSON text with its type intact, so only a JSON unsigned integer is
            // a time and only an object of known verdicts is a verdict map.
            let read = || -> anyhow::Result<(u64, BTreeMap<String, Verdict>)> {
                let (Some(decided_ms), Some(verdicts)) = (decided_ms, verdicts) else {
                    anyhow::bail!("Its evidence is not strict JSON with a time and a verdict map.");
                };
                Ok((serde_json::from_str(&decided_ms)?, serde_json::from_str(&verdicts)?))
            };
            let (decided_ms, verdicts) =
                read().map_err(|e| e.context(format!("The stored decision for {key} could not be read.")))?;
            stored.push(Stored {
                key,
                record,
                decided_ms,
                verdicts,
            });
        }
        let audit = self
            .policy
            .audit_intermediate_holds(&audit_candidates, now_ms, max_known_granted_ms);
        if audit.has_conflicts() {
            return Err(ApiError::conflict(audit.format_error()));
        }
        Ok(Board::build(self.policy.clone(), now_ms, clock_skew_ms, stored, limit))
    }
}

/// One stored request as copied from the store: its key, its record, its decision time and
/// verdict map as JSON text (each `None` when the evidence is not strict JSON or lacks it), and
/// the full evidence text ONLY for unmigrated intermediate (`ebd5116`) live holds.
type RawRow = (String, Record, Option<String>, Option<String>, Option<String>);

struct SnapshotData {
    now_ms: u64,
    wall_now_ms: u64,
    high_water_ms: u64,
    clock_skew_ms: u64,
    max_known_granted_ms: Option<u64>,
    rows: Vec<RawRow>,
}

/// Opens the store read-only, copies each row's own columns plus the decision time and the
/// verdict map that SQLite extracts from its evidence, then reads the clock, all inside one
/// snapshot. No other part of the evidence, such as the policy or the samples it repeats, leaves
/// SQLite for normal rows, so a read's memory grows with the records and their verdict maps, not
/// the policy.
/// SQLite's `->` keeps each value's JSON type, where `json_extract` would turn JSON `false` into
/// 0 and a string holding an object into that object. SQLite also reads JSON5, which the broker
/// never writes, so evidence that `json_valid` does not call strict JSON yields neither value. The
/// caller fails the read for a row without both. The
/// snapshot opens at the first query, so every row copied here committed before `clock` runs.
/// The connection, and with it the read lock, ends when this returns, on success or error, so
/// nothing the caller does next can hold up a writer.
fn snapshot(path: &Path, clock: impl FnOnce() -> Result<u64, ApiError>) -> Result<SnapshotData, ApiError> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    let tx = db.transaction()?;
    let tables = tx
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    // The broker creates `requests`, `withdrawn` and `ran_locally` in one transaction, the first
    // stores had only `requests`, and later ones no `ran_locally`. So a store with no tables holds
    // no records (a refused first request can leave one), a store with no `withdrawn` has no
    // withdrawn keys, one with no `ran_locally` has no key left to its caller, and a store with
    // tables but no `requests` was not written by the broker.
    let withdrawn = if tables.contains("withdrawn") {
        "EXISTS(SELECT 1 FROM withdrawn WHERE withdrawn.key=requests.key)"
    } else {
        "0"
    };
    let ran_locally = if tables.contains("ran_locally") {
        "(SELECT environment FROM ran_locally WHERE ran_locally.key=requests.key)"
    } else {
        "NULL"
    };
    let high_water_ms = if tables.contains("broker_clock") {
        from_sql_opt_u64(
            tx.query_row("SELECT high_water_ms FROM broker_clock WHERE id=1", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .optional()?
            .flatten(),
            0,
        )?
        .unwrap_or(0)
    } else {
        0
    };
    let (max_known_granted_ms, rows) = if tables.contains("requests") {
        let columns = table_columns(&tx, "requests")?;
        let has_granted = columns.contains("granted_ms");
        let granted_col = if has_granted { "granted_ms" } else { "NULL" };
        let expires_at_col = if columns.contains("expires_at_ms") {
            "expires_at_ms"
        } else {
            "NULL"
        };
        let fence_col = if columns.contains("fence") { "fence" } else { "NULL" };
        let expired_col = if columns.contains("expired_ms") {
            "expired_ms"
        } else {
            "NULL"
        };
        let max_g = if has_granted {
            from_sql_opt_u64(
                tx.query_row("SELECT MAX(granted_ms) FROM requests", [], |r| {
                    r.get::<_, Option<i64>>(0)
                })?,
                0,
            )?
        } else {
            None
        };
        let rows = tx
            .prepare(&format!(
                "SELECT key,project,model,environment,child,{withdrawn},
                    iif(json_valid(evidence),evidence->'$.now',NULL),
                    iif(json_valid(evidence),evidence->'$.decision.verdicts',NULL),{ran_locally},
                    {granted_col},{expires_at_col},{fence_col},{expired_col},
                    CASE WHEN environment IS NOT NULL AND child IS NULL AND NOT ({withdrawn})
                              AND ({granted_col}) IS NOT NULL AND ({expires_at_col}) IS NULL
                              AND ({expired_col}) IS NULL
                         THEN evidence ELSE NULL END
                 FROM requests"
            ))?
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    Record {
                        project: r.get(1)?,
                        model: r.get(2)?,
                        environment: r.get(3)?,
                        child: r.get(4)?,
                        withdrawn: r.get(5)?,
                        ran_locally: r.get(8)?,
                        granted_ms: from_sql_opt_u64(r.get(9)?, 9)?,
                        expires_at_ms: from_sql_opt_u64(r.get(10)?, 10)?,
                        intermediate_expires_at_ms: None,
                        fence: from_sql_opt_u64(r.get(11)?, 11)?.map(Fence),
                        expired_ms: from_sql_opt_u64(r.get(12)?, 12)?,
                    },
                    r.get(6)?,
                    r.get(7)?,
                    r.get(13)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<RawRow>>>()?;
        (max_g, rows)
    } else if tables.is_empty() {
        (None, Vec::new())
    } else {
        return Err(anyhow::anyhow!(
            "The thread store {} has no requests table. Fleet did not write it.",
            path.display()
        )
        .into());
    };
    let wall_now_ms = clock()?;
    Ok(SnapshotData {
        now_ms: wall_now_ms.max(high_water_ms),
        wall_now_ms,
        high_water_ms,
        clock_skew_ms: high_water_ms.saturating_sub(wall_now_ms),
        max_known_granted_ms,
        rows,
    })
}

#[cfg(test)]
#[path = "threads_tests.rs"]
mod tests;
