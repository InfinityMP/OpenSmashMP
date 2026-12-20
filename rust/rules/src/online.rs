// SPDX-License-Identifier: GPL-3.0-or-later
//! What the game's own Online mode keeps about its players, in the same file as the results:
//!
//! - `players`: the number the game knows each account by, its principal id;
//! - `powers`: each account's record with each fighter (its GSP), as the game made it. Only the game reads them;
//! - `conduct`: what the game held against a player after a match.

use rusqlite::{params, OptionalExtension};

use crate::results::Results;

pub(crate) const SCHEMA: &str = "
CREATE TABLE players (
    pid     INTEGER PRIMARY KEY,
    account TEXT    NOT NULL UNIQUE
);
CREATE TABLE powers (
    account TEXT    NOT NULL,
    fighter INTEGER NOT NULL,                -- the game's own number for it
    record  BLOB    NOT NULL,
    PRIMARY KEY (account, fighter)
) WITHOUT ROWID;
CREATE TABLE conduct (
    id      INTEGER PRIMARY KEY,
    account TEXT    NOT NULL,
    at      INTEGER NOT NULL,
    kind    TEXT    NOT NULL                 -- idle or unsporting
);
CREATE INDEX conduct_account ON conduct (account, at);
PRAGMA user_version = 2;";

/// The first player's id is the next one (OpenSmash's server starts there too).
const BEFORE_FIRST_PID: i64 = 1_000_000;

/// What the game tells its server a player did wrong. (What each number means was seen in a few matches only.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conduct {
    /// The game ended the player's session for doing nothing.
    Idle,
    /// The game warned the player: falling again and again on purpose, say.
    Unsporting,
}

impl Conduct {
    pub fn name(self) -> &'static str {
        match self {
            Conduct::Idle => "idle",
            Conduct::Unsporting => "unsporting",
        }
    }
}

impl Results {
    /// The number the game knows `account` by. It never changes, and no two accounts have the same.
    pub fn pid(&mut self, account: &str) -> rusqlite::Result<u64> {
        let tx = self.db.transaction()?;
        let known = tx.query_row("SELECT pid FROM players WHERE account = ?1", [account], |r| r.get(0)).optional()?;
        let pid: i64 = match known {
            Some(pid) => pid,
            None => tx.query_row(
                "INSERT INTO players (pid, account) SELECT COALESCE(MAX(pid), ?1) + 1, ?2 FROM players RETURNING pid",
                params![BEFORE_FIRST_PID, account],
                |r| r.get(0),
            )?,
        };
        tx.commit()?;
        Ok(pid as u64)
    }

    pub fn keep_power(&self, account: &str, fighter: u8, record: &[u8]) -> rusqlite::Result<()> {
        self.db
            .prepare_cached("INSERT OR REPLACE INTO powers (account, fighter, record) VALUES (?1, ?2, ?3)")?
            .execute(params![account, fighter, record])?;
        Ok(())
    }

    /// The records `account`'s game posted, by fighter.
    pub fn powers(&self, account: &str) -> rusqlite::Result<Vec<(u8, Vec<u8>)>> {
        self.db
            .prepare_cached("SELECT fighter, record FROM powers WHERE account = ?1 ORDER BY fighter")?
            .query_map([account], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    pub fn misbehaved(&self, account: &str, what: Conduct, now: i64) -> rusqlite::Result<()> {
        self.db.prepare_cached("INSERT INTO conduct (account, at, kind) VALUES (?1, ?2, ?3)")?.execute(params![
            account,
            now,
            what.name()
        ])?;
        Ok(())
    }

    /// What `account` did, in order.
    pub fn conduct(&self, account: &str) -> rusqlite::Result<Vec<String>> {
        self.db
            .prepare_cached("SELECT kind FROM conduct WHERE account = ?1 ORDER BY id")?
            .query_map([account], |r| r.get(0))?
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_by_account() {
        let mut r = Results::in_memory().unwrap();
        assert_eq!((r.pid("ann").unwrap(), r.pid("bee").unwrap(), r.pid("ann").unwrap()), (1_000_001, 1_000_002, 1_000_001));
        r.keep_power("ann", 7, b"old").unwrap();
        r.keep_power("ann", 7, b"new").unwrap();
        r.keep_power("ann", 1, b"one").unwrap();
        assert_eq!(r.powers("ann").unwrap(), [(1, b"one".to_vec()), (7, b"new".to_vec())]);
        assert_eq!(r.powers("bee").unwrap(), []);
        r.misbehaved("bee", Conduct::Unsporting, 5).unwrap();
        assert_eq!(r.conduct("bee").unwrap(), ["unsporting"]);
    }
}
