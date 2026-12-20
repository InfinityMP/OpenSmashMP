// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from OpenSmash-Ultimate's tools/nex/services.py and matchmaking.py; its authors are in README.md. Changed for
// OpenSmashMP in December 2026.
//! The calls only Smash makes, or that are answered its way. Each answer is the simplest the game accepts.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use nex::rmc::Error;
use nex::stream::{Reader, Writer};
use nex::{Context, Extension, MatchmakeSession, Outcome};
use opensmashmp_rules::{Conduct, Results};
use tracing::{error, info, warn};

use crate::online::{locked, Players};

const MATCHMAKE_EXTENSION: u16 = 109;
const UTILITY: u16 = 110;
const DATA_STORE: u16 = 115;
const SCREENING: u16 = 124;

const NO_OBJECT: Error = Error(0x8069_0004);
/// Calls whose answer the game does not read.
const DATA_STORE_UNREAD: &[u32] =
    &[3, 6, 11, 18, 22, 26, 31, 32, 37, 41, 51, 56, 57, 58, 74, 76, 78, 79, 83, 86, 89, 91, 92, 94, 96, 97];
/// A fighter's record: the fighter, three numbers, a time, a number.
const POWER: usize = 25;
/// Where a match's conduct record says what its player did.
const CONDUCT_AT: usize = 52;
/// An arena's game mode, and where its game puts the arena's password in what it says of it: 8 characters and their end.
const ARENA: u32 = 7;
const PASSWORD_AT: std::ops::Range<usize> = 180..189;

pub struct Services {
    players: Arc<Players>,
    results: Arc<Mutex<Results>>,
}

fn written(write: impl FnOnce(&mut Writer)) -> Outcome {
    let mut w = Writer::new();
    write(&mut w);
    Outcome::Reply(w.finish())
}

impl Services {
    pub fn new(players: Arc<Players>, results: Arc<Mutex<Results>>) -> Self {
        Services { players, results }
    }

    /// Something of the results for the account that calls. The calls come on the threads that carry the matches, which
    /// must not wait for a disk.
    fn kept<T>(&self, cx: &Context, ask: impl FnOnce(&Results, &str) -> rusqlite::Result<T>) -> Result<T, Outcome> {
        let account = self.players.account(cx.pid).ok_or(Outcome::Error(Error::PERMISSION_DENIED))?;
        tokio::task::block_in_place(|| ask(&locked(&self.results), &account)).map_err(|e| {
            error!("a player's records: {e}");
            Outcome::Error(Error::INVALID_OPERATION)
        })
    }

    /// The game posts a fighter's record as a match is set up and again after it: the GSP it works out itself.
    fn keep_power(&self, cx: &Context, body: &[u8]) -> Outcome {
        let record = Reader::new(body).structure().ok().map(|(_, mut r)| r.rest());
        let Some(record) = record.filter(|r| r.len() == POWER) else { return Outcome::Error(Error::INVALID_ARGUMENT) };
        match self.kept(cx, |r, account| r.keep_power(account, record[0], record)) {
            Ok(()) => Outcome::Reply(Vec::new()),
            Err(e) => e,
        }
    }

    /// Asked at sign-in: the records posted. (What the structure after them says is not known.)
    fn powers(&self, cx: &Context) -> Outcome {
        match self.kept(cx, |r, account| r.powers(account)) {
            Ok(records) => written(|w| {
                w.list(&records, |w, (fighter, record)| {
                    w.u8(*fighter);
                    w.structure(0, |w| w.bytes(record));
                });
                w.structure(0, |w| w.bytes(&[0; 20]));
            }),
            Err(e) => e,
        }
    }

    /// The game keeps a record of how its player behaves: sent as a match starts, with another number once it ended.
    fn conduct(&self, cx: &Context, body: &[u8]) -> Outcome {
        let what = match body.get(CONDUCT_AT) {
            Some(1) => Some(Conduct::Idle),
            Some(2) => Some(Conduct::Unsporting),
            Some(0 | 6) => None, // (ended well; started)
            other => {
                warn!(pid = cx.pid, ?other, "a conduct record that says something new");
                None
            }
        };
        if let Some(what) = what {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let _ = self.kept(cx, |r, account| r.misbehaved(account, what, now)); // (the game need not know)
            info!(pid = cx.pid, what = what.name(), "conduct");
        }
        Outcome::Reply(Vec::new())
    }
}

impl Extension for Services {
    /// Players who only look at an arena must not be sent its password.
    fn shown(&self, room: &mut MatchmakeSession) {
        if room.game_mode == ARENA {
            room.application_data.get_mut(PASSWORD_AT).into_iter().for_each(|p| p.fill(0));
        }
    }

    fn call(&self, cx: &Context, protocol: u16, method: u32, body: &[u8]) -> Option<Outcome> {
        Some(match (protocol, method) {
            // Asked with the kind of play (1 Quickplay, 7 arenas) before it looks for players; 0 lets it go on.
            (MATCHMAKE_EXTENSION, 58) => written(|w| w.u32(0)),
            (UTILITY, 9) => written(|w| w.structure(0, |w| w.bytes(&[0; 12]))),
            (UTILITY, 10) => written(|w| {
                w.structure(0, |w| {
                    w.u16(0);
                    w.u32(u32::MAX);
                })
            }),
            (UTILITY, 11) => written(|w| w.u32(0)),       // GetGameEvents: none
            (DATA_STORE, 8) => Outcome::Error(NO_OBJECT), // GetMeta: as for a new player
            // PostMetaBinary: not kept; the object's number is the player's.
            (DATA_STORE, 21) => written(|w| w.u64(cx.pid)),
            (DATA_STORE, 38) => self.conduct(cx, body),
            (DATA_STORE, 60 | 61) => written(|w| w.u32(0)),
            (DATA_STORE, 82) => self.keep_power(cx, body),
            (DATA_STORE, 84) => self.powers(cx),
            (DATA_STORE, 95) => written(|w| w.structure(0, |w| w.bool(false))),
            (DATA_STORE, m) if DATA_STORE_UNREAD.contains(&m) => Outcome::Reply(Vec::new()),
            (SCREENING, 1) => Outcome::Reply(Vec::new()),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// The real game's calls, with the answers of the reference it went on with.
    #[test]
    fn as_the_game_accepted_them() {
        let players = Arc::<Players>::default();
        let _stream = players.enter(2, 1_000_001, "ann");
        let s = Services::new(players, Arc::new(Mutex::new(Results::in_memory().unwrap())));
        let cx = Context { pid: 1_000_001, room: None };
        let ask = |protocol, method, body: &str| match s.call(&cx, protocol, method, &hex(body)) {
            Some(Outcome::Reply(answer)) => answer.iter().map(|b| format!("{b:02x}")).collect(),
            other => format!("{other:?}"),
        };
        let power = "001900000007b40500007b000000b4050000000000000000000001000000";
        for (protocol, method, body, answer) in [
            (109, 58, "07000000", "00000000"),
            (110, 9, "000d00000006000000030000000300555300", "000c000000000000000000000000000000"),
            (110, 10, "0015000000000c000000000000000000000000000000ffffffff", "00060000000000ffffffff"),
            (110, 11, "000c000000040000000600656e2d555300", "00000000"),
            (115, 60, "", "00000000"),
            (115, 61, "", "00000000"),
            (115, 84, "", "0000000000140000000000000000000000000000000000000000000000"),
            (115, 95, "", "000100000000"),
            (115, 21, "00", "41420f0000000000"),
            (115, 82, power, ""),
            (115, 84, "", &format!("0100000007{power}00140000000000000000000000000000000000000000000000")),
        ] {
            assert_eq!(ask(protocol, method, body), answer, "{protocol}/{method}");
        }
        assert_eq!(s.call(&cx, 115, 8, &[]), Some(Outcome::Error(NO_OBJECT)));
        assert_eq!(s.call(&cx, 115, 82, &hex("000100000007")), Some(Outcome::Error(Error::INVALID_ARGUMENT)));
        assert_eq!(s.call(&cx, 201, 1, &[]), None);
    }

    #[test]
    fn an_arenas_password_is_not_shown() {
        let s = Services::new(Arc::default(), Arc::new(Mutex::new(Results::in_memory().unwrap())));
        let shown = |game_mode, length| {
            let mut room = MatchmakeSession { game_mode, application_data: vec![1; length], ..Default::default() };
            s.shown(&mut room);
            room.application_data
        };
        let mut blanked = vec![1; 414];
        blanked[180..189].fill(0);
        assert_eq!(shown(7, 414), blanked);
        assert_eq!(shown(1, 414), [1; 414]);
        assert_eq!(shown(7, 185), [1; 185]);
    }

    #[test]
    fn conduct_is_kept() {
        let players = Arc::<Players>::default();
        let _stream = players.enter(2, 1_000_001, "ann");
        let s = Services::new(players, Arc::new(Mutex::new(Results::in_memory().unwrap())));
        let cx = Context { pid: 1_000_001, room: None };
        for kind in [6, 2, 6, 0, 6, 1, 9] {
            let mut body = vec![0; 1025];
            body[CONDUCT_AT] = kind;
            assert_eq!(s.call(&cx, 115, 38, &body), Some(Outcome::Reply(Vec::new())));
        }
        assert_eq!(s.call(&cx, 115, 38, &[]), Some(Outcome::Reply(Vec::new())));
        assert_eq!(locked(&s.results).conduct("ann").unwrap(), ["unsporting", "idle"]);
    }
}
