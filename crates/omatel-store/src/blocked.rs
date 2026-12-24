// SPDX-License-Identifier: GPL-3.0-or-later
//! The block list both apps share (`blocked.db`). A blocked number's calls
//! are hung up and logged as blocked; its messages are kept, hidden, and
//! raise no notification.

use std::path::Path;

use omatel_contacts::number;
use rusqlite::{params, Connection};

use crate::{now_ms, open, Result};

const MIGRATIONS: &[&str] = &["CREATE TABLE blocked (
        number TEXT PRIMARY KEY,
        raw TEXT NOT NULL,
        added_at INTEGER NOT NULL
    );"];

pub struct BlockList {
    conn: Connection,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Blocked {
    pub number: String,
    pub raw: String,
    pub added_at: i64,
}

impl Blocked {
    /// Whether this entry names `raw`. The number as it was given counts too:
    /// `number` was read in the region of that day, which may have changed.
    fn names(&self, raw: &str, region: &str) -> bool {
        number::same_number(&self.number, raw, region)
            || number::same_number(&self.raw, raw, region)
    }
}

impl BlockList {
    pub fn open(path: &Path) -> Result<BlockList> {
        Ok(BlockList {
            conn: open(Some(path), MIGRATIONS)?,
        })
    }

    pub fn open_in_memory() -> Result<BlockList> {
        Ok(BlockList {
            conn: open(None, MIGRATIONS)?,
        })
    }

    pub fn add(&self, raw: &str, region: &str) -> Result<()> {
        let key = number::normalize(raw, region);
        self.conn.execute(
            "INSERT OR IGNORE INTO blocked (number, raw, added_at) VALUES (?1, ?2, ?3)",
            params![key, raw.trim(), now_ms()],
        )?;
        Ok(())
    }

    /// Unblock every entry that reads as this number; if there is none, those
    /// that name it as it was given.
    pub fn remove(&self, raw: &str, region: &str) -> Result<usize> {
        let (mut hits, rest): (Vec<_>, Vec<_>) = self
            .list()?
            .into_iter()
            .partition(|b| b.number == raw || number::same_number(&b.number, raw, region));
        if hits.is_empty() {
            hits = rest.into_iter().filter(|b| b.names(raw, region)).collect();
        }
        let mut n = 0;
        for b in hits {
            n += self
                .conn
                .execute("DELETE FROM blocked WHERE number = ?1", [&b.number])?;
        }
        Ok(n)
    }

    pub fn list(&self) -> Result<Vec<Blocked>> {
        let mut st = self
            .conn
            .prepare("SELECT number, raw, added_at FROM blocked ORDER BY added_at DESC")?;
        let rows = st.query_map([], |r| {
            Ok(Blocked {
                number: r.get(0)?,
                raw: r.get(1)?,
                added_at: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn is_blocked(&self, raw: &str, region: &str) -> Result<bool> {
        if raw.trim().is_empty() {
            return Ok(false);
        }
        Ok(self.list()?.iter().any(|b| b.names(raw, region)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_match_and_unblock() {
        let b = BlockList::open_in_memory().unwrap();
        b.add("(202) 555-0150", "US").unwrap();
        b.add("+12025550150", "US").unwrap(); // the same key: ignored
        assert_eq!(b.list().unwrap().len(), 1);
        assert!(b.is_blocked("+1 202 555 0150", "US").unwrap());
        assert!(!b.is_blocked("+12025550151", "US").unwrap());
        assert!(!b.is_blocked("", "US").unwrap());
        b.add("SPAMCO", "US").unwrap();
        assert!(b.is_blocked("spamco", "US").unwrap());
        assert_eq!(b.remove("2025550150", "US").unwrap(), 1);
        assert!(!b.is_blocked("+12025550150", "US").unwrap());
    }

    #[test]
    fn a_block_outlives_a_change_of_region() {
        let b = BlockList::open_in_memory().unwrap();
        b.add("2123456789", "US").unwrap(); // stored as +12123456789
        assert!(b.is_blocked("2123456789", "GR").unwrap());
        assert!(b.is_blocked("+302123456789", "GR").unwrap());
        assert!(b.is_blocked("+12123456789", "GR").unwrap());
        assert!(!b.is_blocked("6912345678", "GR").unwrap());
        assert_eq!(b.remove("+302123456789", "GR").unwrap(), 1);
        assert!(b.list().unwrap().is_empty());
    }

    #[test]
    fn unblocking_one_reading_keeps_the_other() {
        let both = || {
            let b = BlockList::open_in_memory().unwrap();
            b.add("2123456789", "US").unwrap(); // stored as +12123456789
            b.add("+302123456789", "GR").unwrap();
            b
        };
        let left = |b: &BlockList| b.list().unwrap().remove(0).number;
        for (unblock, kept) in [
            ("+302123456789", "+12123456789"),
            ("2123456789", "+12123456789"),
            ("+12123456789", "+302123456789"),
        ] {
            let b = both();
            assert_eq!(b.remove(unblock, "GR").unwrap(), 1, "{unblock}");
            assert_eq!(left(&b), kept, "{unblock}");
        }
    }

    #[test]
    fn file_is_private() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sub/blocked.db");
        BlockList::open(&p).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dmode = std::fs::metadata(p.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dmode, 0o700);
    }
}
