//! Durable per-mailbox state: watermark, covered UID ranges, expunge queue.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};

pub const DB_VERSION: u32 = 4;

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxRow {
    pub guid: String,
    pub uidvalidity: u32,
    pub last_indexed_uid: u32,
    pub db_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ensure {
    Ok(MailboxRow),
    Reset,
}

const SCHEMA: &str = "
PRAGMA journal_mode=WAL;
PRAGMA busy_timeout=5000;
CREATE TABLE IF NOT EXISTS mailbox (
  guid TEXT PRIMARY KEY,
  uidvalidity INTEGER NOT NULL,
  last_indexed_uid INTEGER NOT NULL DEFAULT 0,
  db_version INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS covered (
  guid TEXT NOT NULL,
  lo INTEGER NOT NULL,
  hi INTEGER NOT NULL,
  PRIMARY KEY (guid, lo)
);
CREATE TABLE IF NOT EXISTS expunge (
  guid TEXT NOT NULL,
  uid INTEGER NOT NULL,
  queued_at INTEGER NOT NULL,
  PRIMARY KEY (guid, uid)
);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

pub struct State {
    conn: Connection,
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn merge_and_watermark(mut ranges: Vec<(u32, u32)>) -> (Vec<(u32, u32)>, u32) {
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::new();
    for (lo, hi) in ranges {
        if lo == 0 || hi < lo {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            if lo <= last.1.saturating_add(1) {
                last.1 = last.1.max(hi);
                continue;
            }
        }
        merged.push((lo, hi));
    }
    // Dovecot's watermarks are highest-indexed-UID values, not a contiguous
    // prefix from UID 1: real mailboxes can start above 1 (migrated/recreated
    // UIDVALIDITY) and have gaps from messages expunged before indexing.
    let watermark = merged.last().map(|&(_, hi)| hi).unwrap_or(0);
    (merged, watermark)
}

impl State {
    pub fn open(path: &Path) -> Result<State, StateError> {
        let conn = Connection::open(path)?;
        conn.execute_batch(SCHEMA)?;
        // Repair legacy rows written by the old contiguous-from-1 watermark
        // calculation (large mailboxes starting above UID 1 were left at 0,
        // making Dovecot reindex the whole mailbox on every search).
        conn.execute(
            "UPDATE mailbox SET last_indexed_uid = (
                SELECT MAX(hi) FROM covered WHERE covered.guid = mailbox.guid
             ) WHERE EXISTS (
                SELECT 1 FROM covered
                WHERE covered.guid = mailbox.guid
                  AND covered.hi > mailbox.last_indexed_uid
             )",
            [],
        )?;
        Ok(State { conn })
    }

    pub fn ensure_mailbox(
        &mut self,
        guid: &str,
        uidvalidity: u32,
        db_version: u32,
    ) -> Result<Ensure, StateError> {
        let existing: Option<MailboxRow> = self
            .conn
            .query_row(
                "SELECT guid, uidvalidity, last_indexed_uid, db_version FROM mailbox WHERE guid = ?1",
                params![guid],
                |r| {
                    Ok(MailboxRow {
                        guid: r.get(0)?,
                        uidvalidity: r.get(1)?,
                        last_indexed_uid: r.get(2)?,
                        db_version: r.get(3)?,
                    })
                },
            )
            .optional()?;
        match existing {
            Some(row) if row.uidvalidity == uidvalidity && row.db_version == db_version => {
                Ok(Ensure::Ok(row))
            }
            Some(_) => {
                let tx = self.conn.transaction()?;
                tx.execute("DELETE FROM covered WHERE guid = ?1", params![guid])?;
                tx.execute("DELETE FROM expunge WHERE guid = ?1", params![guid])?;
                tx.execute(
                    "UPDATE mailbox SET uidvalidity = ?2, last_indexed_uid = 0, db_version = ?3, updated_at = ?4 WHERE guid = ?1",
                    params![guid, uidvalidity, db_version, now_secs()],
                )?;
                tx.commit()?;
                Ok(Ensure::Reset)
            }
            None => {
                self.conn.execute(
                    "INSERT INTO mailbox(guid, uidvalidity, last_indexed_uid, db_version, updated_at) VALUES (?1, ?2, 0, ?3, ?4)",
                    params![guid, uidvalidity, db_version, now_secs()],
                )?;
                Ok(Ensure::Ok(MailboxRow {
                    guid: guid.to_string(),
                    uidvalidity,
                    last_indexed_uid: 0,
                    db_version,
                }))
            }
        }
    }

    pub fn mailbox(&self, guid: &str) -> Result<Option<MailboxRow>, StateError> {
        Ok(self
            .conn
            .query_row(
                "SELECT guid, uidvalidity, last_indexed_uid, db_version FROM mailbox WHERE guid = ?1",
                params![guid],
                |r| {
                    Ok(MailboxRow {
                        guid: r.get(0)?,
                        uidvalidity: r.get(1)?,
                        last_indexed_uid: r.get(2)?,
                        db_version: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn last_indexed_uid(&self, guid: &str) -> Result<u32, StateError> {
        let v: Option<u32> = self
            .conn
            .query_row(
                "SELECT last_indexed_uid FROM mailbox WHERE guid = ?1",
                params![guid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v.unwrap_or(0))
    }

    /// Record committed UIDs and expunged UIDs, merge covered ranges, update
    /// the watermark and return it.
    pub fn mark_committed(
        &mut self,
        guid: &str,
        indexed: &[u32],
        expunged: &[u32],
    ) -> Result<u32, StateError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO mailbox(guid, uidvalidity, last_indexed_uid, db_version, updated_at) VALUES (?1, 0, 0, ?2, 0)",
            params![guid, DB_VERSION],
        )?;
        let mut ranges: Vec<(u32, u32)> = {
            let mut st = tx.prepare("SELECT lo, hi FROM covered WHERE guid = ?1")?;
            let rows = st.query_map(params![guid], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        for u in indexed.iter().chain(expunged.iter()) {
            if *u > 0 {
                ranges.push((*u, *u));
            }
        }
        let (merged, watermark) = merge_and_watermark(ranges);
        tx.execute("DELETE FROM covered WHERE guid = ?1", params![guid])?;
        {
            let mut ins =
                tx.prepare("INSERT INTO covered(guid, lo, hi) VALUES (?1, ?2, ?3)")?;
            for (lo, hi) in &merged {
                ins.execute(params![guid, lo, hi])?;
            }
        }
        tx.execute(
            "UPDATE mailbox SET last_indexed_uid = ?2, updated_at = ?3 WHERE guid = ?1",
            params![guid, watermark, now_secs()],
        )?;
        tx.commit()?;
        Ok(watermark)
    }

    pub fn enqueue_expunges(&mut self, guid: &str, uids: &[u32]) -> Result<(), StateError> {
        if uids.is_empty() {
            return Ok(());
        }
        let now = now_secs();
        let tx = self.conn.transaction()?;
        {
            let mut ins = tx.prepare(
                "INSERT OR IGNORE INTO expunge(guid, uid, queued_at) VALUES (?1, ?2, ?3)",
            )?;
            for u in uids {
                ins.execute(params![guid, u, now])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Like `take_expunges` but leaves the rows in place until the caller
    /// removes them with `clear_expunges` after the deletion is committed.
    pub fn peek_expunges(&self, guid: &str, limit: usize) -> Result<Vec<u32>, StateError> {
        let mut st = self
            .conn
            .prepare("SELECT uid FROM expunge WHERE guid = ?1 ORDER BY uid LIMIT ?2")?;
        let rows = st.query_map(params![guid, limit as i64], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn take_expunges(&mut self, guid: &str, limit: usize) -> Result<Vec<u32>, StateError> {
        let tx = self.conn.transaction()?;
        let uids: Vec<u32> = {
            let mut st =
                tx.prepare("SELECT uid FROM expunge WHERE guid = ?1 ORDER BY uid LIMIT ?2")?;
            let rows = st.query_map(params![guid, limit as i64], |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        {
            let mut del = tx.prepare("DELETE FROM expunge WHERE guid = ?1 AND uid = ?2")?;
            for u in &uids {
                del.execute(params![guid, u])?;
            }
        }
        tx.commit()?;
        Ok(uids)
    }

    pub fn clear_expunges(&mut self, guid: &str, uids: &[u32]) -> Result<(), StateError> {
        if uids.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut del = tx.prepare("DELETE FROM expunge WHERE guid = ?1 AND uid = ?2")?;
            for u in uids {
                del.execute(params![guid, u])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn forget_mailbox(&mut self, guid: &str) -> Result<(), StateError> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM mailbox WHERE guid = ?1", params![guid])?;
        tx.execute("DELETE FROM covered WHERE guid = ?1", params![guid])?;
        tx.execute("DELETE FROM expunge WHERE guid = ?1", params![guid])?;
        tx.commit()?;
        Ok(())
    }

    pub fn known_mailboxes(&self) -> Result<Vec<String>, StateError> {
        let mut st = self.conn.prepare("SELECT guid FROM mailbox ORDER BY guid")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
