//! Offline operator actions for the thread broker store (`threads.sqlite3`).
//!
//! Every action acquires the same exclusive `serve.lock` flock as `fleet serve`, refusing to run
//! while the broker is active, and runs as a read-only dry run unless `--apply` is passed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::path::Path;

use anyhow::Context;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use crate::core::Fence;
use crate::core::threads::{IntermediateAudit, IntermediateCandidate, ThreadPolicy, provider_of};

use super::threads::{from_sql_opt_u64, now_ms, parse_intermediate_evidence, table_columns, to_sql_u64};

/// Acquires the same exclusive `serve.lock` flock held by `fleet serve`.
pub(super) fn acquire_offline_lock(data_dir: &Path) -> anyhow::Result<File> {
    if !data_dir.is_dir() {
        anyhow::bail!(
            "The data folder {} does not exist or is not a folder.",
            data_dir.display()
        );
    }
    let lock_path = data_dir.join("serve.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("Fleet could not open {}.", lock_path.display()))?;
    if rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_err() {
        anyhow::bail!(
            "Another fleet serve already uses the data folder {} ({}). Stop fleet serve before running offline thread-store operations.",
            data_dir.display(),
            lock_path.display()
        );
    }
    Ok(lock)
}

fn store_path(data_dir: &Path) -> anyhow::Result<std::path::PathBuf> {
    let path = data_dir.join("threads.sqlite3");
    if !path.is_file() {
        anyhow::bail!("No thread store exists at {}.", path.display());
    }
    Ok(path)
}

/// Current wall-clock milliseconds for CLI callers.
pub fn current_wall_ms() -> anyhow::Result<u64> {
    now_ms().map_err(|e| anyhow::anyhow!(e.message))
}

#[derive(Debug, Clone, Default)]
pub struct ReconcileOptions {
    pub apply: bool,
    pub expire: BTreeSet<String>,
    pub keep_live: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReconcileHold {
    pub key: String,
    pub environment: String,
    pub model: String,
    pub granted_ms: Option<u64>,
    pub expires_at_ms: Option<u64>,
    pub resolved_deadline_ms: Option<u64>,
    pub fence: Option<u64>,
    pub evidence_error: Option<String>,
    pub ambiguous: bool,
    pub past_original_deadline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReconcileReport {
    pub applied: bool,
    pub effective_now_ms: u64,
    pub holds: Vec<ReconcileHold>,
    pub affected_keys: Vec<String>,
    pub reasons: Vec<String>,
    pub expired_keys: Vec<String>,
    pub kept_live_keys: Vec<String>,
}

struct LoadedStore {
    high_water_ms: u64,
    max_known_granted_ms: Option<u64>,
    candidates: Vec<IntermediateCandidate>,
}

fn load_candidates_tx(tx: &rusqlite::Transaction<'_>) -> anyhow::Result<LoadedStore> {
    let tables: BTreeSet<String> = tx
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !tables.contains("requests") {
        if tables.is_empty() {
            return Ok(LoadedStore {
                high_water_ms: 0,
                max_known_granted_ms: None,
                candidates: Vec::new(),
            });
        }
        anyhow::bail!("The thread store has no requests table. Fleet did not write it.");
    }
    let has_withdrawn = tables.contains("withdrawn");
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
    let columns = table_columns(tx, "requests")?;
    let has_granted = columns.contains("granted_ms");
    let has_expires_at = columns.contains("expires_at_ms");
    let has_fence = columns.contains("fence");
    let has_expired = columns.contains("expired_ms");
    let granted_col = if has_granted { "granted_ms" } else { "NULL" };
    let expires_at_col = if has_expires_at { "expires_at_ms" } else { "NULL" };
    let fence_col = if has_fence { "fence" } else { "NULL" };
    let withdrawn_join = if has_withdrawn {
        "AND NOT EXISTS (SELECT 1 FROM withdrawn WHERE withdrawn.key=requests.key)"
    } else {
        ""
    };
    let expired_filter = if has_expired { "AND expired_ms IS NULL" } else { "" };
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
    let mut stmt = tx.prepare(&format!(
        "SELECT key, model, environment, {granted_col}, {expires_at_col}, {fence_col},
            CASE WHEN ({granted_col}) IS NOT NULL AND ({expires_at_col}) IS NULL THEN evidence ELSE NULL END
         FROM requests
         WHERE environment IS NOT NULL AND child IS NULL
           {withdrawn_join}
           {expired_filter}
         ORDER BY key"
    ))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                from_sql_opt_u64(r.get(3)?, 3)?,
                from_sql_opt_u64(r.get(4)?, 4)?,
                from_sql_opt_u64(r.get(5)?, 5)?.map(Fence),
                r.get::<_, Option<String>>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut candidates = Vec::with_capacity(rows.len());
    for (key, model, environment, granted_ms, expires_at_ms, fence, raw_evidence) in rows {
        let (evidence_ttl, recorded_held, recorded_limits) = if granted_ms.is_some() && expires_at_ms.is_none() {
            let parsed = parse_intermediate_evidence(raw_evidence.as_deref());
            (Some(parsed.ttl), parsed.held, parsed.limits)
        } else {
            (None, None, None)
        };
        candidates.push(IntermediateCandidate {
            key,
            environment,
            model,
            granted_ms,
            expires_at_ms,
            fence,
            evidence_ttl,
            recorded_held,
            recorded_limits,
        });
    }
    Ok(LoadedStore {
        high_water_ms,
        max_known_granted_ms,
        candidates,
    })
}

fn summarize_holds(
    candidates: &[IntermediateCandidate],
    audit: &IntermediateAudit,
    effective_now: u64,
) -> Vec<ReconcileHold> {
    let affected = audit.affected_keys();
    candidates
        .iter()
        .filter(|c| c.is_intermediate() || affected.contains(&c.key))
        .map(|c| {
            let resolved_deadline_ms = c.resolved_deadline();
            let evidence_error = match &c.evidence_ttl {
                Some(Err(e)) => Some(e.clone()),
                _ => None,
            };
            ReconcileHold {
                key: c.key.clone(),
                environment: c.environment.clone(),
                model: c.model.clone(),
                granted_ms: c.granted_ms,
                expires_at_ms: c.expires_at_ms,
                resolved_deadline_ms,
                fence: c.fence.map(|f| f.0),
                evidence_error,
                ambiguous: affected.contains(&c.key),
                past_original_deadline: resolved_deadline_ms.is_some_and(|d| effective_now >= d),
            }
        })
        .collect()
}

/// Validates that the post-reconciliation set of live holds does not exceed configured limits.
fn validate_post_reconcile_capacity(
    policy: &ThreadPolicy,
    candidates: &[IntermediateCandidate],
    expired_set: &BTreeSet<String>,
) -> anyhow::Result<()> {
    let live: Vec<&IntermediateCandidate> = candidates.iter().filter(|c| !expired_set.contains(&c.key)).collect();
    let to_u32 = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut by_env: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut by_provider: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for h in &live {
        by_env.entry(h.environment.as_str()).or_default().push(h.key.as_str());
        by_provider
            .entry(provider_of(&h.model))
            .or_default()
            .push(h.key.as_str());
    }
    for (host_name, host) in &policy.hosts {
        let mut host_keys = Vec::new();
        for (env_name, env_cfg) in &host.environments {
            if let Some(keys) = by_env.get(env_name.as_str()) {
                let count = to_u32(keys.len());
                if (env_cfg.limit > 0 && count > env_cfg.limit) || (env_cfg.limit == 0 && count > 1) {
                    anyhow::bail!(
                        "Keeping [{}] live on environment '{env_name}' would exceed limit {}. Expire the reclaimed hold(s) with --expire.",
                        keys.join(", "),
                        env_cfg.limit
                    );
                }
                host_keys.extend(keys.iter().copied());
            }
        }
        let host_count = to_u32(host_keys.len());
        if (host.limit > 0 && host_count > host.limit) || (host.limit == 0 && host_count > 1) {
            anyhow::bail!(
                "Keeping [{}] live on host '{host_name}' would exceed limit {}. Expire the reclaimed hold(s) with --expire.",
                host_keys.join(", "),
                host.limit
            );
        }
    }
    for (prov, keys) in &by_provider {
        if let Some(&lim) = policy.providers.get(*prov) {
            let count = to_u32(keys.len());
            if (lim > 0 && count > lim) || (lim == 0 && count > 1) {
                anyhow::bail!(
                    "Keeping [{}] live for provider '{prov}' would exceed limit {lim}. Expire the reclaimed hold(s) with --expire.",
                    keys.join(", ")
                );
            }
        }
    }
    Ok(())
}

/// Inspects or reconciles intermediate holds offline. Dry run by default (`options.apply == false`).
pub fn reconcile_store(
    data_dir: &Path,
    policy: &ThreadPolicy,
    options: &ReconcileOptions,
    wall_now_ms: u64,
) -> anyhow::Result<ReconcileReport> {
    let _lock = acquire_offline_lock(data_dir)?;
    let path = store_path(data_dir)?;

    let overlap: Vec<&String> = options.expire.intersection(&options.keep_live).collect();
    if !overlap.is_empty() {
        anyhow::bail!(
            "Keys cannot appear in both --expire and --keep-live: [{}].",
            overlap.into_iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }

    if !options.apply {
        let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        let tx = db.transaction()?;
        let loaded = load_candidates_tx(&tx)?;
        let effective_now = wall_now_ms.max(loaded.high_water_ms);
        let audit = policy.audit_intermediate_holds(&loaded.candidates, effective_now, loaded.max_known_granted_ms);
        let holds = summarize_holds(&loaded.candidates, &audit, effective_now);
        return Ok(ReconcileReport {
            applied: false,
            effective_now_ms: effective_now,
            holds,
            affected_keys: audit.affected_keys().into_iter().collect(),
            reasons: audit.reasons,
            expired_keys: Vec::new(),
            kept_live_keys: Vec::new(),
        });
    }

    let mut db = Connection::open(&path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let loaded = load_candidates_tx(&tx)?;
    let effective_now = wall_now_ms.max(loaded.high_water_ms);
    let audit = policy.audit_intermediate_holds(&loaded.candidates, effective_now, loaded.max_known_granted_ms);
    let candidate_map: BTreeMap<&str, &IntermediateCandidate> =
        loaded.candidates.iter().map(|c| (c.key.as_str(), c)).collect();
    for key in options.expire.iter().chain(options.keep_live.iter()) {
        if !candidate_map.contains_key(key.as_str()) {
            anyhow::bail!("Key '{key}' is not a live-candidate hold in {}.", path.display());
        }
    }
    let affected = audit.affected_keys();
    let unresolved: Vec<String> = affected
        .iter()
        .filter(|k| !options.expire.contains(*k) && !options.keep_live.contains(*k))
        .cloned()
        .collect();
    if !unresolved.is_empty() {
        anyhow::bail!(
            "Refusing to guess for ambiguous hold(s): [{}]. Pass --expire <key> or --keep-live <key> for every affected key.",
            unresolved.join(", ")
        );
    }

    let has_any_intermediate = loaded.candidates.iter().any(IntermediateCandidate::is_intermediate);
    if !has_any_intermediate && options.expire.is_empty() && options.keep_live.is_empty() {
        return Ok(ReconcileReport {
            applied: false,
            effective_now_ms: effective_now,
            holds: Vec::new(),
            affected_keys: Vec::new(),
            reasons: Vec::new(),
            expired_keys: Vec::new(),
            kept_live_keys: Vec::new(),
        });
    }

    // Determine final disposition for every hold being touched.
    let mut to_expire: BTreeSet<String> = options.expire.clone();
    let mut to_keep_live: BTreeSet<String> = options.keep_live.clone();
    for c in &loaded.candidates {
        if to_expire.contains(&c.key) || to_keep_live.contains(&c.key) {
            continue;
        }
        if c.is_intermediate() {
            if c.resolved_deadline().is_some_and(|d| effective_now >= d) {
                to_expire.insert(c.key.clone());
            } else {
                to_keep_live.insert(c.key.clone());
            }
        }
    }

    // Never allow an operator to keep an already-overdue hold live without bumping its deadline
    // explicitly, and never allow the kept-live holds to violate capacity limits.
    validate_post_reconcile_capacity(policy, &loaded.candidates, &to_expire)?;

    // Ensure current schema columns and broker_clock table exist.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));
         CREATE TABLE IF NOT EXISTS broker_clock (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             high_water_ms INTEGER NOT NULL
         );",
    )?;
    let columns = table_columns(&tx, "requests")?;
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
    let now_sql = to_sql_u64(effective_now).map_err(|e| anyhow::anyhow!(e.message))?;

    for key in &to_expire {
        let c = candidate_map[key.as_str()];
        let granted = c.granted_ms.unwrap_or(effective_now);
        let expires_at = c.resolved_deadline().unwrap_or(granted);
        let fence = match c.fence {
            Some(f) => f.0,
            None => {
                max_fence = max_fence.saturating_add(1);
                max_fence
            }
        };
        tx.execute(
            "UPDATE requests
             SET granted_ms=?1, expires_at_ms=?2, fence=?3, expired_ms=COALESCE(expired_ms, ?4)
             WHERE key=?5",
            params![
                to_sql_u64(granted).map_err(|e| anyhow::anyhow!(e.message))?,
                to_sql_u64(expires_at).map_err(|e| anyhow::anyhow!(e.message))?,
                to_sql_u64(fence).map_err(|e| anyhow::anyhow!(e.message))?,
                now_sql,
                key
            ],
        )?;
    }

    for key in &to_keep_live {
        let c = candidate_map[key.as_str()];
        let granted = c.granted_ms.unwrap_or(effective_now);
        let expires_at = match c.resolved_deadline() {
            Some(d) if d > effective_now => d,
            Some(d) => {
                // Operator explicitly asked to keep live a hold whose original deadline had passed
                // or was rolled back; preserve its original deadline if still valid, else extend
                // one policy lifetime from effective_now.
                let _ = d;
                effective_now.saturating_add(policy.hold_ttl_ms.get())
            }
            None => effective_now.saturating_add(policy.hold_ttl_ms.get()),
        };
        let fence = match c.fence {
            Some(f) => f.0,
            None => {
                max_fence = max_fence.saturating_add(1);
                max_fence
            }
        };
        tx.execute(
            "UPDATE requests
             SET granted_ms=?1, expires_at_ms=?2, fence=?3, expired_ms=NULL
             WHERE key=?4",
            params![
                to_sql_u64(granted).map_err(|e| anyhow::anyhow!(e.message))?,
                to_sql_u64(expires_at).map_err(|e| anyhow::anyhow!(e.message))?,
                to_sql_u64(fence).map_err(|e| anyhow::anyhow!(e.message))?,
                key
            ],
        )?;
    }

    tx.execute(
        "INSERT INTO broker_clock (id, high_water_ms) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET high_water_ms=MAX(high_water_ms, excluded.high_water_ms)",
        [now_sql],
    )?;
    tx.commit()?;

    let holds = summarize_holds(&loaded.candidates, &audit, effective_now);
    Ok(ReconcileReport {
        applied: true,
        effective_now_ms: effective_now,
        holds,
        affected_keys: affected.into_iter().collect(),
        reasons: audit.reasons,
        expired_keys: to_expire.into_iter().collect(),
        kept_live_keys: to_keep_live.into_iter().collect(),
    })
}

/// Formats a human-readable summary of a [`ReconcileReport`].
pub fn format_reconcile_report(report: &ReconcileReport) -> String {
    let mut out = String::new();
    let mode = if report.applied { "applied" } else { "dry-run" };
    out.push_str(&format!(
        "thread-store reconcile ({mode}), effective_now_ms={}\n",
        report.effective_now_ms
    ));
    if report.holds.is_empty() && report.affected_keys.is_empty() {
        out.push_str("No unmigrated or ambiguous intermediate holds found.\n");
        return out;
    }
    for h in &report.holds {
        let status = if let Some(err) = &h.evidence_error {
            format!("unusable evidence: {err}")
        } else if h.ambiguous {
            "ambiguous".to_owned()
        } else if h.past_original_deadline {
            "past original deadline".to_owned()
        } else {
            "live".to_owned()
        };
        out.push_str(&format!(
            "  key={} env={} model={} granted_ms={:?} deadline_ms={:?} fence={:?} ({status})\n",
            h.key, h.environment, h.model, h.granted_ms, h.resolved_deadline_ms, h.fence
        ));
    }
    for reason in &report.reasons {
        out.push_str(&format!("conflict: {reason}\n"));
    }
    if report.applied {
        out.push_str(&format!(
            "expired: [{}], kept_live: [{}]\n",
            report.expired_keys.join(", "),
            report.kept_live_keys.join(", ")
        ));
    } else if !report.affected_keys.is_empty() {
        out.push_str("Re-run with --apply and --expire <key> / --keep-live <key> for every affected key.\n");
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrepareDowngradeReport {
    pub applied: bool,
    pub live_holds: Vec<String>,
    pub stamped_expired_keys: Vec<String>,
    pub withdrawn_keys: Vec<String>,
    pub ran_locally_count: u64,
}

struct DowngradeScan {
    live_holds: Vec<String>,
    stamped_expired_keys: Vec<String>,
    ran_locally_count: u64,
}

fn scan_downgrade_tx(tx: &rusqlite::Transaction<'_>) -> anyhow::Result<DowngradeScan> {
    let tables: BTreeSet<String> = tx
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !tables.contains("requests") {
        if tables.is_empty() {
            return Ok(DowngradeScan {
                live_holds: Vec::new(),
                stamped_expired_keys: Vec::new(),
                ran_locally_count: 0,
            });
        }
        anyhow::bail!("The thread store has no requests table. Fleet did not write it.");
    }
    let has_withdrawn = tables.contains("withdrawn");
    let withdrawn_join = if has_withdrawn {
        "AND NOT EXISTS (SELECT 1 FROM withdrawn WHERE withdrawn.key=requests.key)"
    } else {
        ""
    };
    let columns = table_columns(tx, "requests")?;
    let has_expired = columns.contains("expired_ms");
    let live_filter = if has_expired { "AND expired_ms IS NULL" } else { "" };
    let live_holds: Vec<String> = tx
        .prepare(&format!(
            "SELECT key FROM requests
             WHERE environment IS NOT NULL AND child IS NULL
               {withdrawn_join}
               {live_filter}
             ORDER BY key"
        ))?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    let stamped_expired_keys: Vec<String> = if has_expired {
        tx.prepare(&format!(
            "SELECT key FROM requests
             WHERE environment IS NOT NULL AND child IS NULL
               AND expired_ms IS NOT NULL
               {withdrawn_join}
             ORDER BY key"
        ))?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?
    } else {
        Vec::new()
    };
    let ran_locally_count = if tables.contains("ran_locally") {
        u64::try_from(tx.query_row("SELECT COUNT(*) FROM ran_locally", [], |r| r.get::<_, i64>(0))?).unwrap_or(0)
    } else {
        0
    };
    Ok(DowngradeScan {
        live_holds,
        stamped_expired_keys,
        ran_locally_count,
    })
}

/// Inspects or prepares the thread store for downgrade to a pre-lease (`main`) broker by
/// recording durably expired holds in the `withdrawn` table so the older broker does not count
/// them as live holds. Dry run by default (`apply == false`).
pub fn prepare_downgrade(data_dir: &Path, apply: bool) -> anyhow::Result<PrepareDowngradeReport> {
    let _lock = acquire_offline_lock(data_dir)?;
    let path = store_path(data_dir)?;

    if !apply {
        let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        let tx = db.transaction()?;
        let scan = scan_downgrade_tx(&tx)?;
        return Ok(PrepareDowngradeReport {
            applied: false,
            live_holds: scan.live_holds,
            stamped_expired_keys: scan.stamped_expired_keys,
            withdrawn_keys: Vec::new(),
            ran_locally_count: scan.ran_locally_count,
        });
    }

    let mut db = Connection::open(&path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let scan = scan_downgrade_tx(&tx)?;
    if !scan.live_holds.is_empty() {
        anyhow::bail!(
            "Cannot prepare downgrade while live holds remain: [{}]. Drain, finish, or withdraw every live hold first.",
            scan.live_holds.join(", ")
        );
    }
    if scan.stamped_expired_keys.is_empty() {
        return Ok(PrepareDowngradeReport {
            applied: false,
            live_holds: Vec::new(),
            stamped_expired_keys: Vec::new(),
            withdrawn_keys: Vec::new(),
            ran_locally_count: scan.ran_locally_count,
        });
    }
    tx.execute_batch("CREATE TABLE IF NOT EXISTS withdrawn (key TEXT PRIMARY KEY REFERENCES requests(key));")?;
    for key in &scan.stamped_expired_keys {
        tx.execute("INSERT OR IGNORE INTO withdrawn (key) VALUES (?1)", [key])?;
    }
    tx.commit()?;
    Ok(PrepareDowngradeReport {
        applied: true,
        live_holds: Vec::new(),
        stamped_expired_keys: scan.stamped_expired_keys.clone(),
        withdrawn_keys: scan.stamped_expired_keys,
        ran_locally_count: scan.ran_locally_count,
    })
}

/// Formats a human-readable summary of a [`PrepareDowngradeReport`].
pub fn format_prepare_downgrade_report(report: &PrepareDowngradeReport) -> String {
    let mut out = String::new();
    let mode = if report.applied { "applied" } else { "dry-run" };
    out.push_str(&format!("thread-store prepare-downgrade ({mode})\n"));
    out.push_str(&format!("  live_holds: {}\n", report.live_holds.len()));
    for k in &report.live_holds {
        out.push_str(&format!("    live: {k}\n"));
    }
    out.push_str(&format!(
        "  stamped_expired_not_withdrawn: {}\n",
        report.stamped_expired_keys.len()
    ));
    for k in &report.stamped_expired_keys {
        out.push_str(&format!("    expired: {k}\n"));
    }
    if report.ran_locally_count > 0 {
        out.push_str(&format!(
            "  note: {} ran_locally record(s) present (downgrade target must understand ran_locally)\n",
            report.ran_locally_count
        ));
    }
    if report.applied {
        out.push_str(&format!(
            "recorded {} expired hold(s) as withdrawn: [{}]\n",
            report.withdrawn_keys.len(),
            report.withdrawn_keys.join(", ")
        ));
    } else if !report.stamped_expired_keys.is_empty() {
        out.push_str("Re-run with --apply once live_holds is 0 to record stamped expired rows in withdrawn.\n");
    }
    out
}
