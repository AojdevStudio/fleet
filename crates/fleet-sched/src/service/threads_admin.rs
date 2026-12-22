//! Offline operator actions for the thread broker store (`threads.sqlite3`).
//!
//! Every action acquires the same exclusive `serve.lock` flock as `fleet serve`, refusing to run
//! while the broker is active, and runs as a read-only dry run unless `--apply` is passed.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::path::Path;

use anyhow::Context;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use crate::core::threads::ThreadPolicy;

use super::threads::{from_sql_opt_u64, now_ms, refuse_unreleased_format, table_columns, to_sql_u64};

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

fn scan_downgrade_tx(tx: &rusqlite::Transaction<'_>, path: &Path) -> anyhow::Result<DowngradeScan> {
    refuse_unreleased_format(tx, path).map_err(|e| anyhow::anyhow!(e.message))?;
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
        let scan = scan_downgrade_tx(&tx, &path)?;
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
    let scan = scan_downgrade_tx(&tx, &path)?;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DependentHold {
    pub key: String,
    pub environment: String,
    pub granted_ms: Option<u64>,
    pub expires_at_ms: Option<u64>,
    pub fence: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResetClockReport {
    pub applied: bool,
    pub previous_high_water_ms: Option<u64>,
    pub new_high_water_ms: Option<u64>,
    pub wall_now_ms: u64,
    pub clock_skew_ms: u64,
    pub max_clock_skew_ms: u64,
    pub stamped_expired_count: u64,
    pub dependent_holds: Vec<DependentHold>,
    pub past_mark_unstamped_keys: Vec<String>,
}

struct ClockScan {
    has_clock_table: bool,
    has_requests_table: bool,
    has_expired_col: bool,
    high_water_ms: Option<u64>,
    stamped_expired_count: u64,
    dependent_holds: Vec<DependentHold>,
    past_mark_unstamped_keys: Vec<String>,
}

fn scan_clock_tx(
    tx: &rusqlite::Transaction<'_>,
    path: &Path,
    policy: &ThreadPolicy,
    wall_now_ms: u64,
) -> anyhow::Result<ClockScan> {
    refuse_unreleased_format(tx, path).map_err(|e| anyhow::anyhow!(e.message))?;
    let tables: BTreeSet<String> = tx
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    let has_clock_table = tables.contains("broker_clock");
    let has_requests_table = tables.contains("requests");
    let has_withdrawn = tables.contains("withdrawn");
    let high_water_ms = if has_clock_table {
        from_sql_opt_u64(
            tx.query_row("SELECT high_water_ms FROM broker_clock WHERE id=1", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .optional()?
            .flatten(),
            0,
        )?
    } else {
        None
    };
    if !has_requests_table {
        if !tables.is_empty() && !has_clock_table {
            anyhow::bail!("The thread store has no requests table. Fleet did not write it.");
        }
        return Ok(ClockScan {
            has_clock_table,
            has_requests_table: false,
            has_expired_col: false,
            high_water_ms,
            stamped_expired_count: 0,
            dependent_holds: Vec::new(),
            past_mark_unstamped_keys: Vec::new(),
        });
    }
    let columns = table_columns(tx, "requests")?;
    let has_granted = columns.contains("granted_ms");
    let has_expires_at = columns.contains("expires_at_ms");
    let has_fence = columns.contains("fence");
    let has_expired_col = columns.contains("expired_ms");
    let granted_col = if has_granted { "granted_ms" } else { "NULL" };
    let expires_at_col = if has_expires_at { "expires_at_ms" } else { "NULL" };
    let fence_col = if has_fence { "fence" } else { "NULL" };
    let withdrawn_join = if has_withdrawn {
        "AND NOT EXISTS (SELECT 1 FROM withdrawn WHERE withdrawn.key=requests.key)"
    } else {
        ""
    };
    let expired_filter = if has_expired_col { "AND expired_ms IS NULL" } else { "" };
    let stamped_expired_count = if has_expired_col {
        u64::try_from(
            tx.query_row("SELECT COUNT(*) FROM requests WHERE expired_ms IS NOT NULL", [], |r| {
                r.get::<_, i64>(0)
            })?,
        )
        .unwrap_or(0)
    } else {
        0
    };
    let mut dependent_holds = Vec::new();
    let mut past_mark_unstamped_keys = Vec::new();
    let mark = high_water_ms.unwrap_or(0);
    let mut stmt = tx.prepare(&format!(
        "SELECT key, environment, {granted_col}, {expires_at_col}, {fence_col}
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
                from_sql_opt_u64(r.get(2)?, 2)?,
                from_sql_opt_u64(r.get(3)?, 3)?,
                from_sql_opt_u64(r.get(4)?, 4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let normal_horizon = wall_now_ms.saturating_add(policy.hold_ttl_ms.get());
    for (key, environment, granted_ms, expires_at_ms, fence) in rows {
        if let Some(deadline) = expires_at_ms
            && mark > 0
            && deadline <= mark
        {
            past_mark_unstamped_keys.push(key.clone());
        }
        let depends_on_mark =
            granted_ms.is_some_and(|g| g > wall_now_ms) || expires_at_ms.is_some_and(|e| e > normal_horizon);
        if depends_on_mark {
            dependent_holds.push(DependentHold {
                key,
                environment,
                granted_ms,
                expires_at_ms,
                fence,
            });
        }
    }
    Ok(ClockScan {
        has_clock_table,
        has_requests_table: true,
        has_expired_col,
        high_water_ms,
        stamped_expired_count,
        dependent_holds,
        past_mark_unstamped_keys,
    })
}

/// Inspects or resets `broker_clock.high_water_ms` back to `wall_now_ms` offline.
/// Dry run by default (`apply == false`).
///
/// Safety: stamped expired holds (`expired_ms IS NOT NULL`) stay expired forever regardless of
/// `high_water_ms`. To guarantee resetting the mark can never revive any hold:
/// - Refuses if `requests` lacks the durable `expired_ms` column.
/// - Stamps `expired_ms = previous_high_water_ms` on any unstamped hold whose `expires_at_ms`
///   was already reached under `previous_high_water_ms` in the same transaction.
///
/// `clock` is read after the write lock is held, so a wait for the lock never stores an old time.
pub fn reset_clock(
    data_dir: &Path,
    policy: &ThreadPolicy,
    apply: bool,
    clock: impl FnOnce() -> anyhow::Result<u64>,
) -> anyhow::Result<ResetClockReport> {
    let _lock = acquire_offline_lock(data_dir)?;
    let path = store_path(data_dir)?;

    if !apply {
        let mut db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        let tx = db.transaction()?;
        let wall_now_ms = clock()?;
        let scan = scan_clock_tx(&tx, &path, policy, wall_now_ms)?;
        let clock_skew_ms = scan.high_water_ms.unwrap_or(0).saturating_sub(wall_now_ms);
        return Ok(ResetClockReport {
            applied: false,
            previous_high_water_ms: scan.high_water_ms,
            new_high_water_ms: scan.high_water_ms,
            wall_now_ms,
            clock_skew_ms,
            max_clock_skew_ms: policy.max_clock_skew_ms.get(),
            stamped_expired_count: scan.stamped_expired_count,
            dependent_holds: scan.dependent_holds,
            past_mark_unstamped_keys: scan.past_mark_unstamped_keys,
        });
    }

    let mut db = Connection::open(&path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Read the clock only after the immediate write lock is held.
    let wall_now_ms = clock()?;
    let scan = scan_clock_tx(&tx, &path, policy, wall_now_ms)?;
    if scan.has_requests_table && !scan.has_expired_col {
        anyhow::bail!(
            "Refusing to reset clock: the store lacks durable expired_ms columns. The broker adds them on its next write."
        );
    }
    let Some(prev_mark) = scan.high_water_ms else {
        return Ok(ResetClockReport {
            applied: false,
            previous_high_water_ms: None,
            new_high_water_ms: None,
            wall_now_ms,
            clock_skew_ms: 0,
            max_clock_skew_ms: policy.max_clock_skew_ms.get(),
            stamped_expired_count: scan.stamped_expired_count,
            dependent_holds: scan.dependent_holds,
            past_mark_unstamped_keys: scan.past_mark_unstamped_keys,
        });
    };
    let clock_skew_ms = prev_mark.saturating_sub(wall_now_ms);
    if prev_mark <= wall_now_ms {
        return Ok(ResetClockReport {
            applied: false,
            previous_high_water_ms: Some(prev_mark),
            new_high_water_ms: Some(prev_mark),
            wall_now_ms,
            clock_skew_ms: 0,
            max_clock_skew_ms: policy.max_clock_skew_ms.get(),
            stamped_expired_count: scan.stamped_expired_count,
            dependent_holds: scan.dependent_holds,
            past_mark_unstamped_keys: scan.past_mark_unstamped_keys,
        });
    }
    let prev_sql = to_sql_u64(prev_mark).map_err(|e| anyhow::anyhow!(e.message))?;
    for key in &scan.past_mark_unstamped_keys {
        tx.execute(
            "UPDATE requests SET expired_ms=COALESCE(expired_ms, ?1) WHERE key=?2",
            params![prev_sql, key],
        )?;
    }
    let wall_sql = to_sql_u64(wall_now_ms).map_err(|e| anyhow::anyhow!(e.message))?;
    if scan.has_clock_table {
        tx.execute("UPDATE broker_clock SET high_water_ms=?1 WHERE id=1", [wall_sql])?;
    }
    tx.commit()?;
    Ok(ResetClockReport {
        applied: true,
        previous_high_water_ms: Some(prev_mark),
        new_high_water_ms: Some(wall_now_ms),
        wall_now_ms,
        clock_skew_ms,
        max_clock_skew_ms: policy.max_clock_skew_ms.get(),
        stamped_expired_count: scan
            .stamped_expired_count
            .saturating_add(u64::try_from(scan.past_mark_unstamped_keys.len()).unwrap_or(0)),
        dependent_holds: scan.dependent_holds,
        past_mark_unstamped_keys: scan.past_mark_unstamped_keys,
    })
}

/// Formats a human-readable summary of a [`ResetClockReport`].
pub fn format_reset_clock_report(report: &ResetClockReport) -> String {
    let mut out = String::new();
    let mode = if report.applied { "applied" } else { "dry-run" };
    out.push_str(&format!("thread-store reset-clock ({mode})\n"));
    out.push_str(&format!(
        "  high_water_ms={:?} wall_now_ms={} clock_skew_ms={} max_clock_skew_ms={}\n",
        report.previous_high_water_ms, report.wall_now_ms, report.clock_skew_ms, report.max_clock_skew_ms
    ));
    out.push_str(&format!(
        "  stamped_expired_holds={} (remain expired regardless of clock mark)\n",
        report.stamped_expired_count
    ));
    if !report.dependent_holds.is_empty() {
        out.push_str("  holds whose deadline depends on the skewed mark:\n");
        for h in &report.dependent_holds {
            out.push_str(&format!(
                "    key={} env={} granted_ms={:?} expires_at_ms={:?} fence={:?}\n",
                h.key, h.environment, h.granted_ms, h.expires_at_ms, h.fence
            ));
        }
    }
    if !report.past_mark_unstamped_keys.is_empty() {
        out.push_str(&format!(
            "  past-mark unstamped holds (stamped expired on --apply): [{}]\n",
            report.past_mark_unstamped_keys.join(", ")
        ));
    }
    if report.applied {
        out.push_str(&format!(
            "reset broker_clock.high_water_ms from {:?} to {:?}\n",
            report.previous_high_water_ms, report.new_high_water_ms
        ));
    } else if report.clock_skew_ms > 0 {
        out.push_str("Re-run with --apply once the host clock is verified to reset high_water_ms to wall_now_ms.\n");
    }
    out
}
