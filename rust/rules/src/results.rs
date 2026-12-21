// SPDX-License-Identifier: GPL-3.0-or-later
//! The players' results, in a SQLite file of this server's own.
//!
//! - `matches`: every match a game reported, once, whichever of its games was first;
//! - `results`: what each player did in a match both games agree on, and the points it gave;
//! - `totals`: the sums of `results` by account and fighter, written with them;
//! - `accounts`: the name an account had in its last match.
//!
//! Both games have to report a match, each signed in with its own account, and to agree on it: one report alone gives
//! nothing, for nobody else can confirm it. A match then gives what [`crate::report::Match::points`] says, and [`FIRST_WIN`]
//! more for an account's first win of the day (UTC) with a fighter; but nothing past [`PAIR_A_DAY`] matches a day of the same
//! two accounts, nothing past [`DAY_POINTS`] points a day, and nothing between two players at one internet address.
//!
//! Two exceptions. A player who quits sends no report: the one who stayed wins alone when their game says the other
//! left and this server saw that player's connection drop within [`QUIT_SEEN`] of the report ([`Results::dropped`]).
//! And a match gives no points when the game held either player idle during it (`conduct`).
//!
//! A report waiting for the other player's is in memory only: a restart in between loses it.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::report::{Claim, End, Match, Mode, Report};

pub const FIRST_WIN: u32 = 50;
pub const PAIR_A_DAY: u32 = 5;
pub const DAY_POINTS: u32 = 2000;
/// Seconds a report waits for the other player's, and the same when the match's id is not exact.
const WAIT: i64 = 900;
const WAIT_INEXACT: i64 = 60;
/// Reports waiting, at most.
const MAX_WAITING: usize = 20_000;
/// Seconds between two reports of one account.
const REPORT_EVERY: i64 = 15;
/// Seconds between a quitter's drop and the other player's report, either way round, for the quit to count.
pub const QUIT_SEEN: i64 = 300;
/// Seconds before a match began that an idle record still counts against it.
const IDLE_BEFORE: i64 = 120;
/// Accounts listed, in all and of each fighter; and the seconds a list is kept before it is made again.
const MAX_TOTAL: u32 = 1000;
const MAX_OF_FIGHTER: u32 = 100;
const BOARD_EVERY: i64 = 30;
const DAY: i64 = 86_400;
const REGION: &str = "infinity";

const SCHEMA: &str = "
CREATE TABLE matches (
    id          INTEGER PRIMARY KEY,
    report_id   TEXT    NOT NULL,            -- the id its games report
    exact       INTEGER NOT NULL,            -- 1: no other match has that id
    mode        TEXT    NOT NULL,            -- quickplay, arena or room
    ranked      INTEGER NOT NULL,
    seconds     INTEGER NOT NULL,
    reported    INTEGER NOT NULL,            -- when it was first reported (seconds since 1970, as every time here)
    confirmed   INTEGER NOT NULL DEFAULT 0,  -- 1: both games agreed on how it ended
    ended       TEXT,                        -- normal, time or left; once confirmed
    stock_start INTEGER
);
CREATE UNIQUE INDEX matches_exact ON matches (report_id) WHERE exact = 1;
CREATE INDEX matches_inexact ON matches (report_id, reported) WHERE exact = 0;
CREATE INDEX matches_reported ON matches (reported);
CREATE TABLE accounts (
    account TEXT NOT NULL PRIMARY KEY,
    name    TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE results (
    match     INTEGER NOT NULL REFERENCES matches (id),
    slot      INTEGER NOT NULL,
    account   TEXT    NOT NULL REFERENCES accounts (account),
    day       INTEGER NOT NULL,              -- days since 1970 (UTC)
    fighter   TEXT    NOT NULL,
    stocks    INTEGER NOT NULL,              -- left at the end
    place     INTEGER NOT NULL,
    won       INTEGER NOT NULL,
    left_it   INTEGER NOT NULL,              -- 1: this player left the match
    points    INTEGER NOT NULL,
    first_win INTEGER NOT NULL,              -- 1: the points have the day's first win with this fighter in them
    PRIMARY KEY (match, slot)
) WITHOUT ROWID;
CREATE INDEX results_day ON results (account, day);
CREATE TABLE totals (
    account TEXT    NOT NULL REFERENCES accounts (account),
    fighter TEXT    NOT NULL,
    points  INTEGER NOT NULL,
    games   INTEGER NOT NULL,
    wins    INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    PRIMARY KEY (account, fighter)
) WITHOUT ROWID;
PRAGMA user_version = 1;";

/// What became of a report's points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Points {
    /// It can give none.
    None,
    /// The other player's report has not come yet.
    Waiting,
    /// The two reports do not agree.
    Differs,
    Already,
    Counted,
}

impl Points {
    pub fn name(self) -> &'static str {
        match self {
            Points::None => "none",
            Points::Waiting => "waiting",
            Points::Differs => "differs",
            Points::Already => "already",
            Points::Counted => "counted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The account reported another match moments ago.
    TooSoon,
    /// `new`: the match had not been reported yet.
    Taken { new: bool, points: Points },
}

struct Said {
    account: String,
    name: String,
    peer: IpAddr,
    claim: Claim,
    /// Whom the server last saw this player play against.
    opponent: Option<String>,
}

impl Said {
    /// Whether it says the other player left.
    fn says_other_left(&self) -> bool {
        self.claim.ended.end == End::Left && self.claim.ended.left == Some(1 - self.claim.slot)
    }
}

struct Waiting {
    since: i64,
    /// The match's row.
    row: i64,
    by: Vec<Said>,
}

pub struct Results {
    pub(crate) db: Connection,
    waiting: HashMap<(bool, String), Waiting>,
    reported: HashMap<String, i64>,
    board: Option<(i64, String)>,
    /// Players whose connection dropped: when, and from which address.
    drops: HashMap<String, (i64, IpAddr)>,
    /// Matches settled since the last [`Results::take_settled`], with results for their players.
    settled: Vec<Settled>,
}

/// A match the games' reports settled, as it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    pub mode: String,
    pub seconds: i64,
    /// In slot order.
    pub players: Vec<Fought>,
}

/// One player of a settled match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fought {
    pub account: String,
    pub name: String,
    pub slot: usize,
    pub fighter: String,
    pub stocks: i64,
    pub place: i64,
    pub won: bool,
    pub quit: bool,
}

/// Settled matches kept for the taking, at most.
const SETTLED_KEPT: usize = 256;

/// What an account is called where anyone can read it.
pub fn public_id(account: &str) -> String {
    let hash = Sha256::digest(format!("opensmash-account\n{account}"));
    hash[..8].iter().map(|b| format!("{b:02x}")).collect()
}

impl Results {
    pub fn open(file: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(file)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        Self::with(db)
    }

    /// Kept nowhere: for tests.
    pub fn in_memory() -> rusqlite::Result<Self> {
        Self::with(Connection::open_in_memory()?)
    }

    fn with(mut db: Connection) -> rusqlite::Result<Self> {
        db.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let tx = db.transaction()?;
        for schema in [SCHEMA, crate::online::SCHEMA].iter().skip(version as usize) {
            tx.execute_batch(schema)?;
        }
        tx.commit()?;
        let (waiting, reported, drops) = (HashMap::new(), HashMap::new(), HashMap::new());
        Ok(Results { db, waiting, reported, board: None, drops, settled: Vec::new() })
    }

    /// The matches settled since the last call (only those with results: not those of one address).
    pub fn take_settled(&mut self) -> Vec<Settled> {
        std::mem::take(&mut self.settled)
    }

    /// Keeps match `id` for [`Results::take_settled`], if it has results.
    fn note_settled(&mut self, id: i64) -> rusqlite::Result<()> {
        let (mode, seconds): (String, i64) =
            self.db.query_row("SELECT mode, seconds FROM matches WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut rows = self.db.prepare_cached(
            "SELECT r.account, a.name, r.slot, r.fighter, r.stocks, r.place, r.won, r.left_it
             FROM results AS r JOIN accounts AS a ON a.account = r.account WHERE r.match = ?1 ORDER BY r.slot",
        )?;
        let players = rows
            .query_map([id], |r| {
                Ok(Fought {
                    account: r.get(0)?,
                    name: r.get(1)?,
                    slot: r.get::<_, i64>(2)? as usize,
                    fighter: r.get(3)?,
                    stocks: r.get(4)?,
                    place: r.get(5)?,
                    won: r.get(6)?,
                    quit: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(rows);
        if players.is_empty() {
            return Ok(());
        }
        if self.settled.len() >= SETTLED_KEPT {
            self.settled.remove(0); // (nobody takes them: the oldest go)
        }
        self.settled.push(Settled { mode, seconds, players });
        Ok(())
    }

    // ---- reports -------------------------------------------------------------------------------
    /// A report of the signed-in `account`, called `name`, from the address `peer`, who last played against `opponent`
    /// as far as the server saw. `now`: seconds since 1970.
    pub fn report(
        &mut self,
        account: &str,
        name: &str,
        peer: IpAddr,
        opponent: Option<&str>,
        r: &Report,
        now: i64,
    ) -> rusqlite::Result<Answer> {
        if self.reported.get(account).is_some_and(|last| now - last < REPORT_EVERY) {
            return Ok(Answer::TooSoon);
        }
        let (id, new, confirmed) = self.match_of(r, now)?;
        let points = match &r.claim {
            None => Points::None,
            Some(_) if confirmed => Points::Already,
            Some(claim) => {
                let opponent = opponent.map(String::from);
                let said = Said { account: account.into(), name: name.into(), peer, claim: claim.clone(), opponent };
                self.claimed(id, r, said, now)?
            }
        };
        if self.reported.len() > 4096 {
            self.reported.retain(|_, last| now - *last < REPORT_EVERY);
        }
        self.reported.insert(account.into(), now); // (last: after an error the game may ask again at once)
        Ok(Answer::Taken { new, points })
    }

    /// The match reported, entered now if it was not: (its row, whether it is new, whether both games agreed on it).
    fn match_of(&self, r: &Report, now: i64) -> rusqlite::Result<(i64, bool, bool)> {
        let since = if r.exact { i64::MIN } else { now - WAIT_INEXACT };
        let known = self
            .db
            .prepare_cached(
                "SELECT id, confirmed FROM matches WHERE report_id = ?1 AND exact = ?2 AND reported >= ?3
                 ORDER BY reported DESC LIMIT 1",
            )?
            .query_row(params![r.id, r.exact, since], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        if let Some((id, confirmed)) = known {
            return Ok((id, false, confirmed));
        }
        self.db.execute(
            "INSERT INTO matches (report_id, exact, mode, ranked, seconds, reported) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![r.id, r.exact, r.mode.name(), r.ranked, r.seconds.min(3600) as i64, now],
        )?;
        Ok((self.db.last_insert_rowid(), true, false))
    }

    fn claimed(&mut self, id: i64, r: &Report, said: Said, now: i64) -> rusqlite::Result<Points> {
        let key = (r.exact, r.id.clone());
        let wait = if r.exact { WAIT } else { WAIT_INEXACT };
        if self.waiting.get(&key).is_none_or(|w| now - w.since > wait) {
            self.make_room(now);
            self.waiting.insert(key.clone(), Waiting { since: now, row: id, by: Vec::new() });
        }
        let by = &mut self.waiting.get_mut(&key).expect("just made").by;
        match by.iter().position(|s| s.account == said.account) {
            Some(i) => by[i] = said,                          // (its newest word)
            None if by.len() == 2 => return Ok(Points::None), // (a third account in a match of two)
            None => by.push(said),
        }
        let [a, b] = by.as_slice() else {
            let quitter = by[0].opponent.clone().filter(|_| by[0].says_other_left());
            let seen =
                quitter.and_then(|q| self.drops.get(&q).filter(|(at, _)| (now - at).abs() <= QUIT_SEEN).map(|d| (q, d.1)));
            return match seen {
                Some((quitter, from)) => self.alone(&key, &quitter, from, now),
                None => Ok(Points::Waiting),
            };
        };
        if a.claim.ended != b.claim.ended || a.claim.slot == b.claim.slot {
            return Ok(Points::Differs);
        }
        let left = a.claim.ended.left.map(|slot| if a.claim.slot == slot { &a.account } else { &b.account });
        let quit_seen = left.and_then(|l| self.drops.get(l)).is_some_and(|(at, _)| (now - at).abs() <= QUIT_SEEN);
        let tx = self.db.transaction()?;
        let points = confirm(&tx, id, a, b, quit_seen, now)?;
        tx.commit()?;
        self.waiting.remove(&key);
        self.board = None;
        self.note_settled(id)?;
        Ok(points)
    }

    /// The one report of `key` counts alone: its player stayed when `quitter`, at the address `from`, dropped.
    fn alone(&mut self, key: &(bool, String), quitter: &str, from: IpAddr, now: i64) -> rusqlite::Result<Points> {
        let w = self.waiting.get(key).expect("waiting");
        let tx = self.db.transaction()?;
        let (row, points) = (w.row, confirm_alone(&tx, w.row, &w.by[0], quitter, from, now)?);
        tx.commit()?;
        self.waiting.remove(key);
        self.board = None;
        self.note_settled(row)?;
        Ok(points)
    }

    /// The connection of `account`, from the address `from`, dropped: a match its opponent says it left may count now.
    /// What came of those it settled.
    pub fn dropped(&mut self, account: &str, from: IpAddr, now: i64) -> rusqlite::Result<Vec<Points>> {
        if self.drops.len() > MAX_WAITING {
            self.drops.retain(|_, (at, _)| now - *at <= QUIT_SEEN);
        }
        self.drops.insert(account.to_string(), (now, from));
        let settled: Vec<(bool, String)> = self
            .waiting
            .iter()
            .filter(|(_, w)| now - w.since <= QUIT_SEEN && w.by.len() == 1)
            .filter(|(_, w)| w.by[0].says_other_left() && w.by[0].opponent.as_deref() == Some(account))
            .map(|(k, _)| k.clone())
            .collect();
        settled.iter().map(|key| self.alone(key, account, from, now)).collect()
    }

    fn make_room(&mut self, now: i64) {
        if self.waiting.len() < MAX_WAITING {
            return;
        }
        self.waiting.retain(|_, w| now - w.since <= WAIT);
        if self.waiting.len() >= MAX_WAITING {
            let mut ages: Vec<i64> = self.waiting.values().map(|w| w.since).collect();
            ages.sort_unstable();
            let half = ages[ages.len() / 2];
            self.waiting.retain(|_, w| w.since > half);
        }
    }

    // ---- what is shown ---------------------------------------------------------------------------
    /// GET /mastery/me. (`veteran`: OpenSmash's bonus for its older records; there is none here.)
    pub fn me(&self, account: &str) -> rusqlite::Result<Value> {
        let mut query = self.db.prepare_cached(
            "SELECT fighter, points, games, wins, last_at FROM totals WHERE account = ?1 ORDER BY points DESC, fighter",
        )?;
        let mut total = 0;
        let rows = query.query_map([account], |r| {
            total += r.get::<_, i64>(1)?;
            Ok(json!({"fighter": r.get::<_, String>(0)?, "points": r.get::<_, i64>(1)?, "veteran": 0,
                "games": r.get::<_, i64>(2)?, "wins": r.get::<_, i64>(3)?, "last_at": r.get::<_, i64>(4)?}))
        })?;
        let fighters = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"region": REGION, "account": public_id(account), "total": total, "fighters": fighters}))
    }

    /// A player's card for the Infinity portal, by gamertag: their points, games and wins in all and with each fighter,
    /// and their place among those with points (in all, and with that fighter). None: nobody of that name played. No
    /// account id is in it.
    pub fn card(&self, name: &str) -> rusqlite::Result<Option<Value>> {
        let account: Option<(String, String)> = self
            .db
            .prepare_cached(
                "SELECT account, name FROM accounts LEFT JOIN totals USING (account) WHERE name = ?1
                 GROUP BY account ORDER BY COALESCE(SUM(points), 0) DESC, account LIMIT 1",
            )?
            .query_row([name], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((account, name)) = account else { return Ok(None) };
        let (total, games, wins): (i64, i64, i64) = self
            .db
            .prepare_cached("SELECT COALESCE(SUM(points), 0), COALESCE(SUM(games), 0), COALESCE(SUM(wins), 0) FROM totals WHERE account = ?1")?
            .query_row([&account], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let (above, of): (i64, i64) = self
            .db
            .prepare_cached(
                "SELECT COUNT(*) FILTER (WHERE n > ?1), COUNT(*) FROM
                   (SELECT SUM(points) AS n FROM totals GROUP BY account HAVING n > 0)",
            )?
            .query_row([total], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut query = self.db.prepare_cached(
            "SELECT t.fighter, t.points, t.games, t.wins,
               (SELECT COUNT(*) FROM totals o WHERE o.fighter = t.fighter AND o.points > t.points),
               (SELECT COUNT(*) FROM totals o WHERE o.fighter = t.fighter AND o.points > 0)
             FROM totals t WHERE t.account = ?1 ORDER BY t.points DESC, t.games DESC, t.fighter",
        )?;
        let fighters = query
            .query_map([&account], |r| {
                let points: i64 = r.get(1)?;
                let place = if points > 0 { r.get::<_, i64>(4)? + 1 } else { 0 };
                let fighter: String = r.get(0)?;
                Ok(json!({"fighter": fighter, "fighterName": crate::fighter_name(&fighter), "points": points,
                    "games": r.get::<_, i64>(2)?, "wins": r.get::<_, i64>(3)?, "place": place,
                    "of": r.get::<_, i64>(5)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let place = if total > 0 { above + 1 } else { 0 };
        Ok(Some(json!({"name": name, "points": total, "games": games, "wins": wins, "place": place, "of": of,
            "fighters": fighters})))
    }

    /// GET /mastery.json: the accounts with the most points, in all and with each fighter. No account id is in it.
    pub fn top(&mut self, now: i64) -> rusqlite::Result<String> {
        if let Some((at, board)) = self.board.as_ref().filter(|(at, _)| now - at < BOARD_EVERY) {
            debug_assert!(*at <= now);
            return Ok(board.clone());
        }
        let row = |account: String, name: String, points: i64| json!({"id": public_id(&account), "name": name, "veteran": 0, "points": points});
        let total = self
            .db
            .prepare_cached(
                "SELECT account, name, SUM(points) AS n FROM totals JOIN accounts USING (account)
                 GROUP BY account HAVING n > 0 ORDER BY n DESC, account LIMIT ?1",
            )?
            .query_map([MAX_TOTAL], |r| Ok(row(r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut fighters: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut query = self.db.prepare_cached(
            "SELECT fighter, account, name, points FROM
               (SELECT *, ROW_NUMBER() OVER (PARTITION BY fighter ORDER BY points DESC, account) AS place
                FROM totals WHERE points > 0)
             JOIN accounts USING (account) WHERE place <= ?1 ORDER BY fighter, place",
        )?;
        let mut rows = query.query([MAX_OF_FIGHTER])?;
        while let Some(r) = rows.next()? {
            fighters.entry(r.get(0)?).or_default().push(row(r.get(1)?, r.get(2)?, r.get(3)?));
        }
        let board =
            json!({"region": REGION, "updated": self.time_text(now)?, "fighters": fighters, "total": total}).to_string();
        self.board = Some((now, board.clone()));
        Ok(board)
    }

    /// The matches reported, for /status.json: {"total", "today", "by_mode", "since"}.
    pub fn matches(&self, now: i64) -> rusqlite::Result<Value> {
        let (total, since): (i64, Option<String>) = self
            .db
            .prepare_cached("SELECT COUNT(*), date(MIN(reported), 'unixepoch') FROM matches")?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let today: i64 = self
            .db
            .prepare_cached("SELECT COUNT(*) FROM matches WHERE reported >= ?1")?
            .query_row([now - now.rem_euclid(DAY)], |r| r.get(0))?;
        let mut by_mode: BTreeMap<String, i64> = Mode::ALL.iter().map(|m| (m.name().into(), 0)).collect();
        let mut query = self.db.prepare_cached("SELECT mode, COUNT(*) FROM matches GROUP BY mode")?;
        for row in query.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
            let (mode, n) = row?;
            by_mode.insert(mode, n);
        }
        Ok(json!({"total": total, "today": today, "by_mode": by_mode, "since": since}))
    }

    /// 2026-12-20T00:00:00Z.
    pub fn time_text(&self, at: i64) -> rusqlite::Result<String> {
        self.db.prepare_cached("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', ?1, 'unixepoch')")?.query_row([at], |r| r.get(0))
    }
}

/// A player of a confirmed match: account, name, slot.
struct Who<'a>(&'a str, &'a str, usize);

/// Enters a match both games agree on, with what it gives each player.
fn confirm(tx: &Transaction, id: i64, a: &Said, b: &Said, quit_seen: bool, now: i64) -> rusqlite::Result<Points> {
    let ended = &a.claim.ended;
    let players = [Who(&a.account, &a.name, a.claim.slot), Who(&b.account, &b.name, b.claim.slot)];
    enter(tx, id, ended, players, a.peer == b.peer, quit_seen, now)
}

/// Enters a match only `stayer` reported, which `quitter` (at `from`) left: the server saw it drop.
fn confirm_alone(
    tx: &Transaction,
    id: i64,
    stayer: &Said,
    quitter: &str,
    from: IpAddr,
    now: i64,
) -> rusqlite::Result<Points> {
    let name: Option<String> =
        tx.query_row("SELECT name FROM accounts WHERE account = ?1", [quitter], |r| r.get(0)).optional()?;
    let name = name.unwrap_or_else(|| quitter.to_string());
    let s = &stayer.claim;
    let players = [Who(&stayer.account, &stayer.name, s.slot), Who(quitter, &name, 1 - s.slot)];
    enter(tx, id, &s.ended, players, stayer.peer == from, true, now)
}

fn enter(
    tx: &Transaction,
    id: i64,
    ended: &Match,
    players: [Who; 2],
    one_address: bool,
    quit_seen: bool,
    now: i64,
) -> rusqlite::Result<Points> {
    tx.execute(
        "UPDATE matches SET confirmed = 1, ended = ?2, stock_start = ?3 WHERE id = ?1",
        params![id, ended.end.name(), ended.stock_start],
    )?;
    if one_address {
        return Ok(Points::None);
    }
    let day = now.div_euclid(DAY);
    let [a, b] = &players;
    let met: u32 = tx.query_row(
        "SELECT COUNT(*) FROM results AS mine JOIN results AS theirs ON theirs.match = mine.match AND theirs.account = ?2
         WHERE mine.account = ?1 AND mine.day = ?3",
        params![a.0, b.0, day],
        |r| r.get(0),
    )?;
    // (the game held one of them idle during it: standing still while the clock runs gives nothing)
    let seconds: i64 = tx.query_row("SELECT seconds FROM matches WHERE id = ?1", [id], |r| r.get(0))?;
    let idle: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM conduct WHERE account IN (?1, ?2) AND kind = 'idle' AND at >= ?3 AND at <= ?4)",
        params![a.0, b.0, now - seconds - IDLE_BEFORE, now],
        |r| r.get(0),
    )?;
    let pays = met < PAIR_A_DAY && !idle;
    for who in &players {
        give(tx, id, who, ended, pays, quit_seen, day, now)?;
    }
    Ok(Points::Counted)
}

#[allow(clippy::too_many_arguments)]
fn give(
    tx: &Transaction,
    id: i64,
    who: &Who,
    ended: &Match,
    pays: bool,
    quit_seen: bool,
    day: i64,
    now: i64,
) -> rusqlite::Result<()> {
    let &Who(account, name, slot) = who;
    let (mine, won) = (&ended.players[slot], ended.winner(quit_seen) == Some(slot));
    tx.execute(
        "INSERT INTO accounts (account, name) VALUES (?1, ?2) ON CONFLICT (account) DO UPDATE SET name = excluded.name",
        params![account, name],
    )?;
    let (today, had_first): (u32, bool) = tx.query_row(
        "SELECT COALESCE(SUM(points), 0), COALESCE(MAX(first_win AND fighter = ?3), 0) FROM results
         WHERE account = ?1 AND day = ?2",
        params![account, day, mine.fighter],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let first_win = pays && won && !had_first;
    let worth = if pays { ended.points(slot, quit_seen) + if first_win { FIRST_WIN } else { 0 } } else { 0 };
    let points = worth.min(DAY_POINTS.saturating_sub(today));
    tx.execute(
        "INSERT INTO results (match, slot, account, day, fighter, stocks, place, won, left_it, points, first_win)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            id,
            slot as i64,
            account,
            day,
            mine.fighter,
            mine.stocks,
            mine.place,
            won,
            ended.left == Some(slot),
            points,
            first_win
        ],
    )?;
    tx.execute(
        "INSERT INTO totals (account, fighter, points, games, wins, last_at) VALUES (?1, ?2, ?3, 1, ?4, ?5)
         ON CONFLICT (account, fighter) DO UPDATE SET points = points + excluded.points, games = games + 1,
           wins = wins + excluded.wins, last_at = excluded.last_at",
        params![account, mine.fighter, points, won, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::tests::{report, result, A, B};

    const DAY0: i64 = 1_700_006_400; // (a UTC midnight)

    struct Play {
        r: Results,
        now: i64,
    }

    fn peer(who: &str) -> IpAddr {
        let n = who.bytes().fold(0u32, |n, b| n.wrapping_mul(31).wrapping_add(u32::from(b)));
        IpAddr::from(n.to_be_bytes())
    }

    impl Play {
        fn new() -> Self {
            Play { r: Results::in_memory().unwrap(), now: DAY0 + 3600 }
        }
        fn say(&mut self, who: &str, at: IpAddr, r: &Report) -> Points {
            self.say_against(who, at, None, r)
        }
        fn say_against(&mut self, who: &str, at: IpAddr, opponent: Option<&str>, r: &Report) -> Points {
            self.r.reported.clear();
            match self.r.report(who, &who.to_uppercase(), at, opponent, r, self.now).unwrap() {
                Answer::Taken { points, .. } => points,
                Answer::TooSoon => panic!("too soon"),
            }
        }
        fn send(&mut self, who: &str, me: usize, n: u32) -> Points {
            self.say(who, peer(who), &report(n, result(me, "normal", -1, 3, A, B), json!({})))
        }
        fn play(&mut self, n: u32, a: &str, b: &str) -> (Points, Points) {
            (self.send(a, 0, n), self.send(b, 1, n))
        }
        fn total(&self, who: &str) -> i64 {
            self.r.me(who).unwrap()["total"].as_i64().unwrap()
        }
    }

    #[test]
    fn both_needed() {
        let mut p = Play::new();
        assert_eq!(p.send("ann", 0, 1), Points::Waiting);
        assert_eq!(p.send("ann", 0, 1), Points::Waiting);
        assert_eq!(p.total("ann"), 0);
        assert_eq!(p.send("bee", 1, 1), Points::Counted);
        assert_eq!((p.total("ann"), p.total("bee")), (170, 60));
        assert_eq!(p.send("ann", 0, 1), Points::Already);
        assert_eq!(p.send("eve", 0, 1), Points::Already);
        assert_eq!((p.total("ann"), p.total("eve")), (170, 0));
        let row = json!({"fighter": "mario", "points": 170, "veteran": 0, "games": 1, "wins": 1, "last_at": p.now});
        assert_eq!(p.r.me("ann").unwrap()["fighters"], json!([row]));
    }

    #[test]
    fn a_players_card_by_gamertag() {
        let mut p = Play::new();
        assert_eq!(p.r.card("ANN").unwrap(), None, "nobody of that name played");
        p.play(1, "ann", "bee");
        let ann = p.r.card("ANN").unwrap().unwrap();
        assert_eq!((&ann["name"], &ann["points"], &ann["games"], &ann["wins"]), (&json!("ANN"), &json!(170), &json!(1), &json!(1)));
        assert_eq!((&ann["place"], &ann["of"]), (&json!(1), &json!(2)));
        assert_eq!(ann["fighters"][0]["fighter"], A.0);
        assert_eq!(ann["fighters"][0]["fighterName"], "Mario");
        assert_eq!((&ann["fighters"][0]["points"], &ann["fighters"][0]["place"]), (&json!(170), &json!(1)));
        let bee = p.r.card("BEE").unwrap().unwrap();
        assert_eq!((&bee["points"], &bee["wins"], &bee["place"], &bee["of"]), (&json!(60), &json!(0), &json!(2), &json!(2)));
        assert!(!ann.to_string().contains("ann") && ann.get("account").is_none(), "no account id");
        assert_eq!(p.r.card("ann").unwrap(), None, "the gamertag as it is");
    }

    #[test]
    fn settled_matches_are_told() {
        let mut p = Play::new();
        p.play(1, "ann", "bee");
        let s = p.r.take_settled();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].mode.as_str(), s[0].players.len()), ("quickplay", 2));
        let (ann, bee) = (&s[0].players[0], &s[0].players[1]);
        assert_eq!((ann.name.as_str(), ann.slot, ann.fighter.as_str(), ann.won, ann.quit), ("ANN", 0, A.0, true, false));
        assert_eq!((bee.name.as_str(), bee.slot, bee.won), ("BEE", 1, false));
        assert!(p.r.take_settled().is_empty());
        // one address: no results, nothing told
        let home = peer("home");
        p.say("cat", home, &report(2, result(0, "normal", -1, 3, A, B), json!({})));
        p.say("dan", home, &report(2, result(1, "normal", -1, 3, A, B), json!({})));
        assert!(p.r.take_settled().is_empty());
        // a quit the server saw
        let mut p = Play::new();
        p.r.dropped("ann", peer("ann"), p.now).unwrap();
        p.now += 10;
        quit(&mut p, 1);
        let s = p.r.take_settled();
        let ann = s[0].players.iter().find(|f| f.account == "ann").unwrap();
        assert!(ann.quit && !ann.won);
        assert!(s[0].players.iter().any(|f| f.account == "bee" && f.won));
    }

    #[test]
    fn they_must_agree() {
        let mut p = Play::new();
        p.send("ann", 0, 1);
        let other = report(1, result(1, "normal", -1, 3, ("mario", 0, 2), ("fox", 2, 1)), json!({}));
        assert_eq!(p.say("bee", peer("bee"), &other), Points::Differs);
        assert_eq!(p.send("eve", 1, 1), Points::None); // (a third account does not settle it)
        assert_eq!(p.total("ann") + p.total("bee"), 0);
        assert_eq!(p.send("bee", 1, 1), Points::Counted); // (its newest word agrees)
    }

    #[test]
    fn not_the_same_player() {
        let mut p = Play::new();
        p.send("ann", 0, 1);
        assert_eq!(p.send("bee", 0, 1), Points::Differs);
    }

    #[test]
    fn one_address() {
        let mut p = Play::new();
        let home = peer("home");
        p.say("ann", home, &report(1, result(0, "normal", -1, 3, A, B), json!({})));
        assert_eq!(p.say("bee", home, &report(1, result(1, "normal", -1, 3, A, B), json!({}))), Points::None);
        assert_eq!(p.total("ann") + p.total("bee"), 0);
        assert_eq!(p.send("ann", 0, 1), Points::Already);
    }

    #[test]
    fn who_left_gets_nothing() {
        let mut p = Play::new();
        for (who, me) in [("ann", 0), ("bee", 1)] {
            p.say(who, peer(who), &report(1, result(me, "left", 0, 3, A, B), json!({})));
        }
        assert_eq!((p.total("ann"), p.total("bee")), (0, 50), "nobody saw ann drop: bee only played");
    }

    /// bee's report that ann (slot 0) left, against ann as far as the server saw.
    fn quit(p: &mut Play, n: u32) -> Points {
        let r = report(n, result(1, "left", 0, 3, ("mario", 1, 0), ("fox", 2, 0)), json!({}));
        p.say_against("bee", peer("bee"), Some("ann"), &r)
    }

    #[test]
    fn a_quit_the_server_saw_wins_alone() {
        // dropped first, then reported
        let mut p = Play::new();
        p.r.dropped("ann", peer("ann"), p.now).unwrap();
        p.now += 10;
        assert_eq!(quit(&mut p, 1), Points::Counted);
        assert_eq!((p.total("ann"), p.total("bee")), (0, 120 + FIRST_WIN as i64));
        assert_eq!(p.r.me("ann").unwrap()["fighters"][0]["games"], 1, "the quit is in ann's record");
        // reported first, then dropped
        let mut p = Play::new();
        assert_eq!(quit(&mut p, 1), Points::Waiting);
        p.now += 20;
        assert_eq!(p.r.dropped("ann", peer("ann"), p.now).unwrap(), [Points::Counted]);
        assert_eq!(p.total("bee"), 120 + FIRST_WIN as i64);
    }

    #[test]
    fn a_quit_counts_only_as_seen() {
        let mut p = Play::new();
        assert_eq!(quit(&mut p, 1), Points::Waiting, "no drop seen");
        assert_eq!(p.r.dropped("eve", peer("eve"), p.now).unwrap(), [], "somebody else's drop");
        p.now += QUIT_SEEN + 1;
        assert_eq!(p.r.dropped("ann", peer("ann"), p.now).unwrap(), [], "too late");
        let mut p = Play::new();
        p.r.dropped("ann", peer("ann"), p.now - QUIT_SEEN - 1).unwrap();
        assert_eq!(quit(&mut p, 1), Points::Waiting, "too long before");
        let mut p = Play::new();
        p.r.dropped("ann", peer("bee"), p.now).unwrap();
        assert_eq!(quit(&mut p, 1), Points::None, "the quitter at the stayer's address");
        let mut p = Play::new();
        p.r.dropped("ann", peer("ann"), p.now).unwrap();
        let mine = report(1, result(1, "left", 1, 3, ("mario", 1, 0), ("fox", 2, 0)), json!({}));
        assert_eq!(p.say_against("bee", peer("bee"), Some("ann"), &mine), Points::Waiting, "says it left itself");
    }

    #[test]
    fn quits_by_the_same_pair_are_limited_too() {
        let mut p = Play::new();
        for n in 1..=PAIR_A_DAY + 1 {
            p.now += 60;
            p.r.dropped("ann", peer("ann"), p.now).unwrap();
            assert_eq!(quit(&mut p, n), Points::Counted);
        }
        let paid: i64 =
            p.r.db.query_row("SELECT COUNT(*) FROM results WHERE account = 'bee' AND points > 0", [], |r| r.get(0)).unwrap();
        assert_eq!(paid, i64::from(PAIR_A_DAY));
    }

    #[test]
    fn idle_matches_give_nothing() {
        let mut p = Play::new();
        p.r.misbehaved("bee", crate::online::Conduct::Idle, p.now - 30).unwrap();
        assert_eq!(p.play(1, "ann", "bee"), (Points::Waiting, Points::Counted));
        assert_eq!((p.total("ann"), p.total("bee")), (0, 0));
        // an idle record from long before the match is not this match's
        p.now += 3600;
        assert_eq!(p.play(2, "ann", "bee"), (Points::Waiting, Points::Counted));
        assert_eq!(p.total("ann"), 170);
    }

    #[test]
    fn first_win_of_the_day() {
        let mut p = Play::new();
        p.play(1, "ann", "bee");
        p.play(2, "ann", "bee");
        assert_eq!(p.total("ann"), 170 + 120);
        for (who, me) in [("ann", 0), ("bee", 1)] {
            p.say(who, peer(who), &report(3, result(me, "normal", -1, 3, ("link", 2, 1), B), json!({})));
        }
        assert_eq!(p.total("ann"), 170 + 120 + 170);
        p.now += DAY;
        p.play(4, "ann", "bee");
        assert_eq!(p.total("ann"), 170 + 120 + 170 + 170);
    }

    #[test]
    fn pair_limit() {
        let mut p = Play::new();
        for n in 0..PAIR_A_DAY + 3 {
            assert_eq!(p.play(n, "ann", "bee").1, Points::Counted);
        }
        assert_eq!(p.total("bee"), i64::from(60 * PAIR_A_DAY));
        assert_eq!(p.r.me("bee").unwrap()["fighters"][0]["games"], PAIR_A_DAY + 3);
        p.play(100, "ann", "cat");
        assert_eq!(p.total("cat"), 60);
        p.now += DAY;
        p.play(101, "ann", "bee");
        assert_eq!(p.total("bee"), i64::from(60 * (PAIR_A_DAY + 1)));
    }

    #[test]
    fn day_limit() {
        let mut p = Play::new();
        for n in 0..40 {
            p.play(n, "ann", &format!("p{n}"));
        }
        assert_eq!(p.total("ann"), i64::from(DAY_POINTS));
        p.now += DAY;
        p.play(99, "ann", "bee");
        assert_eq!(p.total("ann"), i64::from(DAY_POINTS) + 170);
    }

    #[test]
    fn waits_only_so_long() {
        let mut p = Play::new();
        p.send("ann", 0, 1);
        p.now += WAIT + 1;
        assert_eq!(p.send("bee", 1, 1), Points::Waiting);
        assert_eq!(p.send("ann", 0, 1), Points::Counted);
    }

    /// Not exact: the pair's next match has the same id.
    #[test]
    fn id_of_the_players() {
        let mut p = Play::new();
        let say = |p: &mut Play, who: &str, me| {
            p.say(who, peer(who), &report(1, result(me, "normal", -1, 3, A, B), json!({"exact": false})))
        };
        assert_eq!((say(&mut p, "ann", 0), say(&mut p, "bee", 1)), (Points::Waiting, Points::Counted));
        assert_eq!(say(&mut p, "ann", 0), Points::Already); // (sent again: its answer was lost)
        p.now += 200;
        assert_eq!((say(&mut p, "ann", 0), say(&mut p, "bee", 1)), (Points::Waiting, Points::Counted));
        assert_eq!(p.total("bee"), 120);
        assert_eq!(p.r.matches(p.now).unwrap()["total"], 2);
    }

    #[test]
    fn one_report_at_a_time() {
        let mut p = Play::new();
        let r = report(1, result(0, "normal", -1, 3, A, B), json!({}));
        let mut say = |now| p.r.report("ann", "Ann", peer("ann"), None, &r, now).unwrap();
        assert_eq!(say(DAY0), Answer::Taken { new: true, points: Points::Waiting });
        assert_eq!(say(DAY0 + 14), Answer::TooSoon);
        assert_eq!(say(DAY0 + 15), Answer::Taken { new: false, points: Points::Waiting });
    }

    #[test]
    fn matches_played() {
        let mut p = Play::new();
        p.play(1, "ann", "bee");
        p.now += DAY;
        p.say("ann", peer("ann"), &report(2, Value::Null, json!({"mode": "room", "players": 4})));
        let played =
            json!({"total": 2, "today": 1, "by_mode": {"quickplay": 1, "arena": 0, "room": 1}, "since": "2023-11-15"});
        assert_eq!(p.r.matches(p.now).unwrap(), played);
    }

    #[test]
    fn board() {
        let mut p = Play::new();
        p.play(1, "ann", "bee");
        for (who, me) in [("cat", 0), ("ann", 1)] {
            p.say(who, peer(who), &report(2, result(me, "normal", -1, 3, A, ("mario", 0, 2)), json!({})));
        }
        let text = p.r.top(p.now).unwrap();
        assert!(!text.contains("ann")); // (no account id where anyone can read)
        let d: Value = serde_json::from_str(&text).unwrap();
        let of = |v: &Value| {
            let rows = v.as_array().unwrap().iter();
            rows.map(|r| (r["name"].as_str().unwrap().to_string(), r["points"].as_i64().unwrap())).collect::<Vec<_>>()
        };
        assert_eq!(of(&d["total"]), [("ANN".into(), 230), ("CAT".into(), 170), ("BEE".into(), 60)]);
        assert_eq!(of(&d["fighters"]["mario"]), [("ANN".into(), 230), ("CAT".into(), 170)]);
        assert_eq!(d["total"][0]["id"], p.r.me("ann").unwrap()["account"]);
        assert_eq!(d["updated"], "2023-11-15T01:00:00Z");
    }

    /// The sums kept are the sums of the results.
    #[test]
    fn totals_match_the_results() {
        let mut p = Play::new();
        for n in 0..30 {
            p.play(n, ["ann", "bee", "cat"][n as usize % 3], ["dan", "eve"][n as usize % 2]);
        }
        let off: i64 = p.r.db.query_row(
            "SELECT COUNT(*) FROM totals AS t WHERE (points, games, wins) <>
               (SELECT SUM(points), COUNT(*), SUM(won) FROM results AS r WHERE r.account = t.account AND r.fighter = t.fighter)",
            [], |r| r.get(0)).unwrap();
        assert_eq!(off, 0);
    }

    #[test]
    fn kept() {
        let file = std::env::temp_dir().join(format!("opensmashmp-test-{}.db", std::process::id()));
        let mut p = Play { r: Results::open(&file).unwrap(), now: DAY0 };
        p.play(1, "ann", "bee");
        drop(p);
        let mut p = Play { r: Results::open(&file).unwrap(), now: DAY0 };
        assert_eq!(p.total("ann"), 170);
        assert_eq!(p.send("ann", 0, 1), Points::Already);
        drop(p);
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{end}", file.display()));
        }
    }
}
