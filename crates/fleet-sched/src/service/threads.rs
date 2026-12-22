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
use crate::core::threads::{Decision, HoldGrant, Holds, Record, Reply, Request, ThreadPolicy, Transition, Verdict};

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

pub(super) fn table_columns(db: &Connection, table: &str) -> rusqlite::Result<BTreeSet<String>> {
    db.prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect()
}

/// Refuses a store that an unreleased development build wrote with a hold's grant time and no
/// deadline. Such a hold may already have lost its slot, and the store can't say. Every path that
/// opens the store calls this before it reads holds or writes anything.
pub(super) fn refuse_unreleased_format(db: &Connection, path: &Path) -> Result<(), ApiError> {
    let columns = table_columns(db, "requests")?;
    if !columns.contains("granted_ms") {
        return Ok(());
    }
    if !columns.contains("expires_at_ms")
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM requests WHERE granted_ms IS NOT NULL AND expires_at_ms IS NULL)",
            [],
            |r| r.get(0),
        )?
    {
        return Err(unreleased_format(path));
    }
    Ok(())
}

fn unreleased_format(path: &Path) -> ApiError {
    ApiError::conflict(format!(
        "Fleet can't use the thread store {}. An unreleased development build wrote it, with hold grant times but no deadlines. Fleet changed no data in it. To start an empty store, stop fleet serve and everything else that has the file open, then move the file aside together with any file beside it that has the same name plus -wal, -shm, or -journal, because those can hold saved data. The new store won't know about any slot the old one held.",
        path.display()
    ))
}

/// Ensures the `requests` table has all hold-lease columns and backfills any live hold whose
/// lease metadata is missing — including rows inserted by an older binary after a downgrade.
///
/// Safe rule for pre-migration / downgraded holds:
/// - Shape 1 (pre-lease, `granted_ms IS NULL` and `expires_at_ms IS NULL`): treated as granted at
///   `now` with `expires_at_ms = now + hold_ttl_ms`, so it is never expired instantly.
/// - Shape 2 (current, `expires_at_ms IS NOT NULL`): preserves its stored `expires_at_ms`.
/// - Any live hold missing `fence` receives a strictly increasing fence in deterministic key order.
fn migrate_requests(
    tx: &rusqlite::Transaction<'_>,
    now: u64,
    hold_ttl_ms: NonZeroU64,
    path: &Path,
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
            // `refuse_unreleased_format` ran first in this transaction.
            (Some(_), None) => return Err(unreleased_format(path)),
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
        refuse_unreleased_format(&tx, path)?;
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
            let record = tx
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
            let expired_filter = if has_expired { "AND expired_ms IS NULL" } else { "" };
            let candidates: Vec<(String, Record)> = {
                let mut query = tx.prepare(&format!(
                    "SELECT key, project, model, environment, {granted_col}, {expires_at_col}, {fence_col}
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
                            fence: from_sql_opt_u64(r.get(6)?, 6)?.map(Fence),
                            expired_ms: None,
                        },
                    ))
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };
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
            migrate_requests(&tx, now, self.policy.hold_ttl_ms, path)?;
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
        let mut stored = Vec::with_capacity(rows.len());
        for (key, record, decided_ms, verdicts) in rows {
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
        Ok(Board::build(self.policy.clone(), now_ms, clock_skew_ms, stored, limit))
    }
}

/// One stored request as copied from the store: its key, its record, and its decision time and
/// verdict map as JSON text, each `None` when the evidence is not strict JSON or lacks it.
type RawRow = (String, Record, Option<String>, Option<String>);

struct SnapshotData {
    now_ms: u64,
    wall_now_ms: u64,
    high_water_ms: u64,
    clock_skew_ms: u64,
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
    let rows = if tables.contains("requests") {
        refuse_unreleased_format(&tx, path)?;
        let columns = table_columns(&tx, "requests")?;
        let granted_col = if columns.contains("granted_ms") {
            "granted_ms"
        } else {
            "NULL"
        };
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
        tx.prepare(&format!(
            "SELECT key,project,model,environment,child,{withdrawn},
                    iif(json_valid(evidence),evidence->'$.now',NULL),
                    iif(json_valid(evidence),evidence->'$.decision.verdicts',NULL),{ran_locally},
                    {granted_col},{expires_at_col},{fence_col},{expired_col}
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
                    fence: from_sql_opt_u64(r.get(11)?, 11)?.map(Fence),
                    expired_ms: from_sql_opt_u64(r.get(12)?, 12)?,
                },
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<RawRow>>>()?
    } else if tables.is_empty() {
        Vec::new()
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
        rows,
    })
}

#[cfg(test)]
#[path = "threads_tests.rs"]
mod tests;
