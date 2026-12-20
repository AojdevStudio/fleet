//! One transaction checks and holds a T3 slot. Only a new reservation returns a launch target.
//! The board reads what the broker recorded, in one snapshot, and never writes.
use std::collections::{BTreeMap, BTreeSet};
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

fn now_ms() -> Result<u64, ApiError> {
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

fn to_sql_u64(value: u64) -> Result<i64, ApiError> {
    Ok(i64::try_from(value).map_err(anyhow::Error::from)?)
}

fn from_sql_opt_u64(value: Option<i64>, col: usize) -> rusqlite::Result<Option<u64>> {
    value
        .map(|v| u64::try_from(v).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(col, v)))
        .transpose()
}

fn table_columns(tx: &rusqlite::Transaction<'_>, table: &str) -> rusqlite::Result<BTreeSet<String>> {
    tx.prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect()
}

/// Migrates a pre-lease `requests` table to add `granted_ms` and `fence` columns.
///
/// Safe rule for pre-migration holds: any live hold without a grant time is treated as granted at
/// migration time (`now`), so it is never expired instantly, and receives a strictly increasing
/// fence in deterministic key order.
fn migrate_requests(
    tx: &rusqlite::Transaction<'_>,
    has_granted: bool,
    has_fence: bool,
    now: u64,
) -> Result<(), ApiError> {
    if has_granted && has_fence {
        return Ok(());
    }
    if !has_granted {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN granted_ms INTEGER")?;
    }
    if !has_fence {
        tx.execute_batch("ALTER TABLE requests ADD COLUMN fence INTEGER")?;
    }
    let mut max_fence = from_sql_opt_u64(
        tx.query_row("SELECT MAX(fence) FROM requests", [], |r| r.get::<_, Option<i64>>(0))?,
        0,
    )?
    .unwrap_or(0);
    let keys: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT key FROM requests
             WHERE environment IS NOT NULL AND child IS NULL
               AND NOT EXISTS (SELECT 1 FROM withdrawn WHERE withdrawn.key=requests.key)
               AND (granted_ms IS NULL OR fence IS NULL)
             ORDER BY key",
        )?;
        stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    let now_sql = to_sql_u64(now)?;
    for key in keys {
        max_fence = max_fence.saturating_add(1);
        let fence_sql = to_sql_u64(max_fence)?;
        tx.execute(
            "UPDATE requests
             SET granted_ms=COALESCE(granted_ms, ?1), fence=COALESCE(fence, ?2)
             WHERE key=?3",
            params![now_sql, fence_sql, key],
        )?;
    }
    Ok(())
}

impl Broker {
    fn apply(&self, path: &Path, request: &Request) -> Result<Response, ApiError> {
        self.apply_at(path, request, now_ms()?)
    }

    fn apply_at(&self, path: &Path, request: &Request, now: u64) -> Result<Response, ApiError> {
        let key = request.key();
        let mut db = Connection::open(path)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS requests (
            key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
            environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL,
            granted_ms INTEGER, fence INTEGER
        );
        CREATE TABLE IF NOT EXISTS withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key))",
        )?;
        let columns = table_columns(&tx, "requests")?;
        let has_granted = columns.contains("granted_ms");
        let has_fence = columns.contains("fence");
        let granted_col = if has_granted { "granted_ms" } else { "NULL" };
        let fence_col = if has_fence { "fence" } else { "NULL" };
        // Only the first local decision creates `ran_locally`, so a store that never had one is
        // written exactly as an older broker would write it. A missing table holds no such key.
        let has_local = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ran_locally')",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        let ran_locally = if has_local {
            "(SELECT environment FROM ran_locally WHERE key=?1)"
        } else {
            "NULL"
        };
        let record = tx
            .query_row(
                &format!(
                    "SELECT project,model,environment,child,EXISTS(SELECT 1 FROM withdrawn WHERE key=?1),
                    {ran_locally},{granted_col},{fence_col} FROM requests WHERE key=?1"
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
                        fence: from_sql_opt_u64(r.get(7)?, 7)?.map(Fence),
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
        let mut holds = Holds::default();
        let mut unmigrated_holds: u64 = 0;
        {
            let mut query = tx.prepare(&format!(
                "SELECT project, model, environment, {granted_col}, {fence_col} FROM requests
             WHERE environment IS NOT NULL AND child IS NULL
               AND NOT EXISTS (SELECT 1 FROM withdrawn WHERE withdrawn.key=requests.key)"
            ))?;
            let rows = query.query_map([], |r| {
                Ok(Record {
                    project: r.get(0)?,
                    model: r.get(1)?,
                    environment: r.get(2)?,
                    child: None,
                    withdrawn: false,
                    ran_locally: None,
                    granted_ms: from_sql_opt_u64(r.get(3)?, 3)?,
                    fence: from_sql_opt_u64(r.get(4)?, 4)?.map(Fence),
                })
            })?;
            for row in rows {
                let candidate = row?;
                if candidate.granted_ms.is_none() || candidate.fence.is_none() {
                    unmigrated_holds = unmigrated_holds.saturating_add(1);
                }
                holds.record_at(&candidate, now, self.policy.hold_ttl_ms);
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
        let last_fence = Fence(max_stored_fence.saturating_add(unmigrated_holds));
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
            )
            .map_err(ApiError::bad_request)?;
        let evidence_of = |decision: &Decision| {
            let mut evidence = json!({
                "request": request, "policy": self.policy, "held": holds.environments,
                "now": now, "stale_ms": self.stale_ms, "decision": decision
            });
            if !self.policy.providers.is_empty() {
                evidence["provider_held"] = json!(holds.providers);
            }
            evidence.to_string()
        };
        let save = |project: &str,
                    model: &str,
                    environment: Option<&str>,
                    grant: Option<HoldGrant>,
                    evidence: String|
         -> Result<usize, ApiError> {
            let granted_ms = grant.map(|g| to_sql_u64(g.granted_ms)).transpose()?;
            let fence = grant.map(|g| to_sql_u64(g.fence.0)).transpose()?;
            Ok(tx.execute(
                "INSERT INTO requests (key,project,model,environment,evidence,granted_ms,fence)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(key) DO UPDATE SET
                     environment=excluded.environment,
                     evidence=excluded.evidence,
                     granted_ms=excluded.granted_ms,
                     fence=excluded.fence",
                params![key, project, model, environment, evidence, granted_ms, fence],
            )?)
        };
        let reply = match transition {
            Transition::Read(reply) => reply,
            Transition::Withdraw => {
                migrate_requests(&tx, has_granted, has_fence, now)?;
                tx.execute("INSERT INTO withdrawn (key) VALUES (?1)", [key])?;
                Reply::Withdrawn
            }
            Transition::Release { environment, child } => {
                migrate_requests(&tx, has_granted, has_fence, now)?;
                tx.execute("UPDATE requests SET child=?1 WHERE key=?2", params![child, key])?;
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
                migrate_requests(&tx, has_granted, has_fence, now)?;
                let environment = decision.target.as_ref().map(|t| t.environment_id.as_str());
                save(project, model, environment, grant, evidence_of(&decision))?;
                match (decision.target, grant) {
                    (Some(target), Some(grant)) => Reply::Launch {
                        target,
                        fence: grant.fence,
                        verdicts: decision.verdicts,
                    },
                    _ => Reply::Waiting {
                        verdicts: decision.verdicts,
                    },
                }
            }
            Transition::Local {
                project,
                model,
                environment,
                decision,
            } => {
                migrate_requests(&tx, has_granted, has_fence, now)?;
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
                Reply::RanLocally {
                    environment: environment.to_owned(),
                }
            }
        };
        let evidence = if matches!(request, Request::Status { .. }) {
            let raw: String = tx.query_row("SELECT evidence FROM requests WHERE key=?1", [key], |r| r.get(0))?;
            Some(serde_json::from_str(&raw).map_err(anyhow::Error::from)?)
        } else {
            None
        };
        tx.commit()?;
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
                        return Ok(Board::build(self.policy.clone(), now_ms, Vec::new(), limit));
                    }
                    Err(e) => return Err(unreadable(e).into()),
                }
            }
            Err(e) => return Err(unreadable(e).into()),
        }
        // The store's read lock ends when `snapshot` returns. Parsing and sorting run after.
        let (now_ms, rows) = snapshot(path, &mut clock)?;
        let stored = rows
            .into_iter()
            .map(|(key, record, decided_ms, verdicts)| {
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
                Ok(Stored {
                    key,
                    record,
                    decided_ms,
                    verdicts,
                })
            })
            .collect::<Result<Vec<_>, ApiError>>()?;
        Ok(Board::build(self.policy.clone(), now_ms, stored, limit))
    }
}

/// One stored request as copied from the store: its key, its record, and its decision time and
/// verdict map as JSON text, each `None` when the evidence is not strict JSON or lacks it.
type RawRow = (String, Record, Option<String>, Option<String>);

/// Opens the store read-only, copies each row's own columns plus the decision time and the
/// verdict map that SQLite extracts from its evidence, then reads the clock, all inside one
/// snapshot. No other part of the evidence, such as the policy or the samples it repeats, leaves
/// SQLite, so a read's memory grows with the records and their verdict maps, not the policy.
/// SQLite's `->` keeps each value's JSON type, where `json_extract` would turn JSON `false` into
/// 0 and a string holding an object into that object. SQLite also reads JSON5, which the broker
/// never writes, so evidence that `json_valid` does not call strict JSON yields neither value. The
/// caller fails the read for a row without both. The
/// snapshot opens at the first query, so every row copied here committed before `clock` runs.
/// The connection, and with it the read lock, ends when this returns, on success or error, so
/// nothing the caller does next can hold up a writer.
fn snapshot(path: &Path, clock: impl FnOnce() -> Result<u64, ApiError>) -> Result<(u64, Vec<RawRow>), ApiError> {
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
    let rows = if tables.contains("requests") {
        let columns = table_columns(&tx, "requests")?;
        let granted_col = if columns.contains("granted_ms") {
            "granted_ms"
        } else {
            "NULL"
        };
        let fence_col = if columns.contains("fence") { "fence" } else { "NULL" };
        tx.prepare(&format!(
            "SELECT key,project,model,environment,child,{withdrawn},
                iif(json_valid(evidence),evidence->'$.now',NULL),
                iif(json_valid(evidence),evidence->'$.decision.verdicts',NULL),{ran_locally},
                {granted_col},{fence_col}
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
                    fence: from_sql_opt_u64(r.get(10)?, 10)?.map(Fence),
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
    Ok((clock()?, rows))
}

#[cfg(test)]
#[path = "threads_tests.rs"]
mod tests;
