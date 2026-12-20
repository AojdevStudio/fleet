//! The append-only event log in SQLite.
//!
//! Each event is written in its own `BEGIN IMMEDIATE` transaction and committed before the
//! scheduler applies it. A failed write leaves the scheduler unchanged.

use std::path::Path;

use anyhow::Context;
use rusqlite::{Connection, TransactionBehavior, params};

use crate::core::{Event, Timestamp};

/// The event log, open for one writer.
#[derive(Debug)]
pub struct EventLog {
    connection: Connection,
}

impl EventLog {
    /// Opens the log at `path`, creating it when it does not exist.
    ///
    /// # Errors
    ///
    /// Fails when SQLite cannot open or set up the file.
    pub fn open(path: &Path) -> anyhow::Result<EventLog> {
        let connection = Connection::open(path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS events (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                at INTEGER NOT NULL,
                event TEXT NOT NULL
            );",
        )?;
        Ok(EventLog { connection })
    }

    /// Every stored event in the order it was applied.
    ///
    /// # Errors
    ///
    /// Fails when a row cannot be read or an event cannot be parsed.
    pub fn read_all(&self) -> anyhow::Result<Vec<(Timestamp, Event)>> {
        let mut statement = self
            .connection
            .prepare("SELECT seq, at, event FROM events ORDER BY seq")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?))
        })?;
        rows.map(|row| {
            let (seq, at, text) = row?;
            let timestamp = Timestamp(
                u64::try_from(at).with_context(|| format!("Event log row seq {seq} has a negative timestamp {at}."))?,
            );
            let event = serde_json::from_str(&text)
                .with_context(|| format!("Event log row seq {seq} could not be parsed as an event."))?;
            Ok((timestamp, event))
        })
        .collect()
    }

    /// Appends one event and commits it.
    ///
    /// # Errors
    ///
    /// Fails when the write or the commit fails. Nothing is stored then.
    pub fn append(&mut self, at: Timestamp, event: &Event) -> anyhow::Result<()> {
        self.append_batch(&[(at, event.clone())])
    }

    /// Appends a batch of events in one atomic `BEGIN IMMEDIATE` transaction and commits it.
    ///
    /// # Errors
    ///
    /// Fails when any write or the commit fails. Nothing in the batch is stored then.
    pub fn append_batch(&mut self, events: &[(Timestamp, Event)]) -> anyhow::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let encoded: Vec<(i64, String)> = events
            .iter()
            .map(|(at, event)| Ok((i64::try_from(at.0)?, serde_json::to_string(event)?)))
            .collect::<anyhow::Result<_>>()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut insert = transaction.prepare("INSERT INTO events (at, event) VALUES (?1, ?2)")?;
            for (at, text) in &encoded {
                insert.execute(params![at, text])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}
