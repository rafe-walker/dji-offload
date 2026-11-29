//! Flight-log tables, kept in the same SQLite file as the offload ledger.
//!
//! - `flight_logs`: one row per distinct log file (BLAKE3 of its bytes).
//! - `log_summary`: the decoded summary of a log (JSON), written by `decode`.
//! - `log_matches`: which ledger flight(s) a log belongs to (or a place for
//!   unmatched logs), rebuilt from scratch by `match`. A log of a split
//!   flight has one row per part.

use anyhow::Result;
use chrono::NaiveDate;
use rusqlite::{Connection, OptionalExtension, params};

use crate::geo::Place;
use crate::ledger::Ledger;

use super::decode::LogSummary;

pub struct Store<'a> {
    db: &'a Connection,
}

/// A registered log file.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRow {
    pub hash: String,
    /// File name as found at the source (the archive copy may carry a suffix).
    pub name: String,
    pub size: u64,
    /// Where it was imported from.
    pub source: String,
    /// Path of the archive copy, relative to the flight-logs root.
    pub archived: String,
}

/// The outcome of matching one log.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchRow {
    pub hash: String,
    pub flight: Option<(NaiveDate, u32)>,
    /// `time`, `time+home`, `time+overlap`, or `place` for an unmatched log.
    pub method: String,
    /// Seconds of overlap with the flight (0 for unmatched logs).
    pub score: f64,
    /// Distance from the log's home point to the flight centre, when used.
    pub dist_m: Option<f64>,
    pub place: Option<Place>,
    /// `(i, n)` when the flight was split: this flight is part `i` of `n` sharing one log.
    pub part: Option<(u32, u32)>,
}

impl<'a> Store<'a> {
    pub fn new(ledger: &'a Ledger) -> Result<Self> {
        let db = ledger.conn();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS flight_logs(hash TEXT PRIMARY KEY, name TEXT NOT NULL, size INTEGER NOT NULL, source TEXT, archived TEXT NOT NULL, added TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS log_summary(hash TEXT PRIMARY KEY, json TEXT NOT NULL, decoded_at TEXT NOT NULL);
             DROP TABLE IF EXISTS log_match;
             CREATE TABLE IF NOT EXISTS log_matches(hash TEXT NOT NULL, date TEXT, num INTEGER, method TEXT NOT NULL, score REAL, dist_m REAL, place TEXT, part_i INTEGER, part_n INTEGER, at TEXT NOT NULL);",
        )?;
        Ok(Self { db })
    }

    pub fn has_log(&self, hash: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM flight_logs WHERE hash=?1",
                [hash],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// True if a log with this source name and size is already registered
    /// (lets `pull` skip downloads without hashing the controller's copy).
    pub fn knows_name_size(&self, name: &str, size: u64) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM flight_logs WHERE name=?1 AND size=?2",
                params![name, size as i64],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn add_log(&self, row: &LogRow) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO flight_logs VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                row.hash,
                row.name,
                row.size as i64,
                row.source,
                row.archived,
                chrono::Local::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn logs(&self) -> Result<Vec<LogRow>> {
        let mut st = self.db.prepare(
            "SELECT hash, name, size, source, archived FROM flight_logs ORDER BY name, hash",
        )?;
        let rows = st.query_map([], |r| {
            Ok(LogRow {
                hash: r.get(0)?,
                name: r.get(1)?,
                size: r.get::<_, i64>(2)? as u64,
                source: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                archived: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn undecoded(&self) -> Result<Vec<LogRow>> {
        let done: std::collections::HashSet<String> =
            self.summaries()?.into_iter().map(|s| s.hash).collect();
        Ok(self
            .logs()?
            .into_iter()
            .filter(|l| !done.contains(&l.hash))
            .collect())
    }

    pub fn save_summary(&self, s: &LogSummary) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO log_summary VALUES (?1, ?2, ?3)",
            params![
                s.hash,
                serde_json::to_string(s)?,
                chrono::Local::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// Every decoded log, oldest first.
    pub fn summaries(&self) -> Result<Vec<LogSummary>> {
        let mut st = self.db.prepare("SELECT json FROM log_summary")?;
        let mut out: Vec<LogSummary> = Vec::new();
        for j in st.query_map([], |r| r.get::<_, String>(0))? {
            if let Ok(s) = serde_json::from_str(&j?) {
                out.push(s);
            }
        }
        out.sort_by(|a, b| a.start_utc.cmp(&b.start_utc).then(a.hash.cmp(&b.hash)));
        Ok(out)
    }

    /// Replace every match at once, so a re-run never leaves stale rows.
    pub fn replace_matches(&self, rows: &[MatchRow]) -> Result<()> {
        self.db.execute_batch("BEGIN")?;
        let res = (|| -> Result<()> {
            self.db.execute("DELETE FROM log_matches", [])?;
            for m in rows {
                self.db.execute(
                    "INSERT INTO log_matches VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        m.hash,
                        m.flight.map(|f| f.0.to_string()),
                        m.flight.map(|f| f.1),
                        m.method,
                        m.score,
                        m.dist_m,
                        m.place.as_ref().map(serde_json::to_string).transpose()?,
                        m.part.map(|p| p.0),
                        m.part.map(|p| p.1),
                        chrono::Local::now().to_rfc3339()
                    ],
                )?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.db.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = self.db.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn matches(&self) -> Result<Vec<MatchRow>> {
        let mut st = self.db.prepare("SELECT hash, date, num, method, score, dist_m, place, part_i, part_n FROM log_matches ORDER BY hash, date, num")?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<u32>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, Option<f64>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<u32>>(7)?,
                r.get::<_, Option<u32>>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (hash, date, num, method, score, dist_m, place, part_i, part_n) = row?;
            let flight = match (date.and_then(|d| d.parse::<NaiveDate>().ok()), num) {
                (Some(d), Some(n)) => Some((d, n)),
                _ => None,
            };
            out.push(MatchRow {
                hash,
                flight,
                method,
                score: score.unwrap_or(0.0),
                dist_m,
                place: place.and_then(|p| serde_json::from_str(&p).ok()),
                part: part_i.zip(part_n),
            });
        }
        Ok(out)
    }
}
