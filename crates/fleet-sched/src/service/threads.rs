//! One transaction checks and holds a T3 slot. Only a new reservation returns a launch target.
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{Json, extract::State};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use super::{ApiError, App};
use crate::core::threads::{Record, Reply, Request, ThreadPolicy, Transition};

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

impl Broker {
    fn apply(&self, path: &Path, request: &Request) -> Result<Response, ApiError> {
        let key = request.key();
        let mut db = Connection::open(path)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS requests (
            key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
            environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key))",
        )?;
        let record = tx
            .query_row(
                "SELECT project,model,environment,child,EXISTS(SELECT 1 FROM withdrawn WHERE key=?1) FROM requests WHERE key=?1",
                [key],
                |r| {
                    Ok(Record {
                        project: r.get(0)?,
                        model: r.get(1)?,
                        environment: r.get(2)?,
                        child: r.get(3)?,
                        withdrawn: r.get(4)?,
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
        let held = tx
            .prepare(
                "SELECT environment, count(*) FROM requests
             WHERE environment IS NOT NULL AND child IS NULL
               AND NOT EXISTS (SELECT 1 FROM withdrawn WHERE withdrawn.key=requests.key) GROUP BY environment",
            )?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        let now = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(anyhow::Error::from)?
                .as_millis(),
        )
        .map_err(anyhow::Error::from)?;
        let transition = self
            .policy
            .transition(request, record, owner.as_deref(), &held, now, self.stale_ms)
            .map_err(ApiError::bad_request)?;
        let reply = match transition {
            Transition::Read(reply) => reply,
            Transition::Withdraw => {
                tx.execute("INSERT INTO withdrawn (key) VALUES (?1)", [key])?;
                Reply::Withdrawn
            }
            Transition::Release { environment, child } => {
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
            } => {
                let environment = decision.target.as_ref().map(|t| &t.environment_id);
                let evidence = json!({
                    "request": request, "policy": self.policy, "held": held,
                    "now": now, "stale_ms": self.stale_ms, "decision": decision
                });
                tx.execute(
                    "INSERT INTO requests (key,project,model,environment,evidence) VALUES (?1,?2,?3,?4,?5)
                    ON CONFLICT(key) DO UPDATE SET environment=excluded.environment,evidence=excluded.evidence",
                    params![key, project, model, environment, evidence.to_string()],
                )?;
                match decision.target {
                    Some(target) => Reply::Launch {
                        target,
                        verdicts: decision.verdicts,
                    },
                    None => Reply::Waiting {
                        verdicts: decision.verdicts,
                    },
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
}
