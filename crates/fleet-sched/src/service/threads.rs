//! One transaction checks and holds a T3 slot. Only a new reservation returns a launch target.
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{Json, extract::State};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

use super::{ApiError, App};
use crate::core::threads::{Inputs, Request, ThreadPolicy};

#[derive(Debug)]
pub(super) struct Broker {
    pub policy: ThreadPolicy,
    pub stale_ms: u64,
}

pub(super) async fn handle(State(app): State<Arc<App>>, Json(request): Json<Request>) -> Result<Json<Value>, ApiError> {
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

impl Broker {
    fn apply(&self, path: &Path, request: &Request) -> Result<Value, ApiError> {
        let (Request::Reserve { key, .. } | Request::Finish { key, .. } | Request::Status { key }) = request;
        if key.trim().is_empty() || key.len() > 200 {
            return Err(ApiError::bad_request("Supply a stable request key of 1 to 200 bytes."));
        }
        let mut db = Connection::open(path)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS requests (
            key TEXT PRIMARY KEY, project TEXT NOT NULL, model TEXT NOT NULL,
            environment TEXT, child TEXT UNIQUE, evidence TEXT NOT NULL
        )",
        )?;
        let existing = tx
            .query_row(
                "SELECT project,model,environment,child,evidence FROM requests WHERE key=?1",
                [key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        if let Some((project, model, env, child, evidence)) = existing {
            let state = if child.is_some() {
                "finished"
            } else if env.is_some() {
                "held"
            } else {
                "waiting"
            };
            match request {
                Request::Status { .. } => {
                    let evidence: Value = serde_json::from_str(&evidence).map_err(anyhow::Error::from)?;
                    return Ok(json!({"state":state,"key":key,"environment":env,"child":child,"evidence":evidence}));
                }
                Request::Finish { child: id, .. } => {
                    if id.trim().is_empty() || env.is_none() || child.as_ref().is_some_and(|saved| saved != id) {
                        return Err(ApiError::bad_request(
                            "Finish requires a held request and its terminal child id.",
                        ));
                    }
                    tx.execute("UPDATE requests SET child=?1 WHERE key=?2", params![id, key])?;
                    tx.commit()?;
                    return Ok(json!({"state":"finished","key":key,"child":id}));
                }
                Request::Reserve {
                    project: p, model: m, ..
                } => {
                    if p != &project || m != &model {
                        return Err(ApiError::bad_request(
                            "This key belongs to a different project or model.",
                        ));
                    }
                    if env.is_some() {
                        return Ok(json!({"state":state,"key":key,"environment":env,"child":child}));
                    }
                }
            }
        }
        let Request::Reserve {
            project,
            model,
            samples,
            ..
        } = request
        else {
            return Err(ApiError::not_found("Unknown thread key."));
        };
        let Some((provider, slug)) = model.split_once('/').filter(|(p, s)| !p.is_empty() && !s.is_empty()) else {
            return Err(ApiError::bad_request("Name the provider and model as provider/model."));
        };
        let held = tx
            .prepare(
                "SELECT environment, count(*) FROM requests
                 WHERE environment IS NOT NULL AND child IS NULL GROUP BY environment",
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
        let decision = self.policy.decide(&Inputs {
            project,
            provider,
            model: slug,
            samples,
            held: &held,
            now,
            stale_ms: self.stale_ms,
        });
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
        tx.commit()?;
        let state = if environment.is_some() { "launch" } else { "waiting" };
        Ok(json!({"state":state,"key":key,"target":decision.target,"verdicts":decision.verdicts}))
    }
}
