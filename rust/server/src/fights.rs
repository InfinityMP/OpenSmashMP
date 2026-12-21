// SPDX-License-Identifier: GPL-3.0-or-later
//! The fights the Infinity portal reads (`GET /seat/v1/fights?after=ID`), for the Discord bot's pictures: one event
//! when a fight is under way (both games talk), one when the games' reports settle it. Gamertags only, never an
//! account, address or room code; nothing with fewer than two named players. Kept in memory only: a restart starts a
//! new `run`, and its ids again from 1. Nothing of this goes in the log.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use opensmashmp_lobby::Lobby;
use opensmashmp_rules::{fighter_name, Settled};
use serde_json::{json, Value};

use crate::online::{locked, Online};

/// Events kept, and given in one answer, at most.
const KEPT: usize = 500;
const PAGE: usize = 100;
/// How long a fight under way waits for its result.
const RESULT_WITHIN: Duration = Duration::from_secs(900);
/// Fights under way kept at most.
const OPEN_KEPT: usize = 2048;
/// How often the lobby, the Online mode and the results are looked at.
const EVERY: Duration = Duration::from_secs(2);

struct Open {
    fight: u64,
    kind: &'static str,
    accounts: Vec<String>,
    at: Instant,
}

pub struct Fights {
    run: String,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    next_fight: u64,
    events: VecDeque<Value>,
    open: Vec<Open>,
    /// The Online mode's matches already told of: room id and when it started.
    told: HashSet<(u32, u64)>,
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Default for Fights {
    fn default() -> Self {
        let mut seed = [0u8; 8];
        let _ = getrandom::getrandom(&mut seed);
        Fights { run: seed.iter().map(|b| format!("{b:02x}")).collect(), inner: Mutex::default() }
    }
}

impl Fights {
    fn push(inner: &mut Inner, mut event: Value) {
        inner.next_id += 1;
        event["id"] = json!(inner.next_id);
        if inner.events.len() >= KEPT {
            inner.events.pop_front();
        }
        inner.events.push_back(event);
    }

    /// A fight is under way: its players as (account, gamertag), in slot order.
    pub fn started(&self, kind: &'static str, players: Vec<(String, String)>, now: Instant) {
        if players.len() < 2 {
            return;
        }
        let mut inner = locked(&self.inner);
        inner.next_fight += 1;
        let fight = inner.next_fight;
        let shown: Vec<Value> =
            players.iter().enumerate().map(|(slot, (_, name))| json!({"name": name, "slot": slot})).collect();
        let event = json!({"fight": fight, "at": unix_ms(), "type": "started", "kind": kind, "players": shown});
        Self::push(&mut inner, event);
        inner.open.retain(|o| now.saturating_duration_since(o.at) < RESULT_WITHIN);
        if inner.open.len() >= OPEN_KEPT {
            inner.open.remove(0);
        }
        inner.open.push(Open { fight, kind, accounts: players.into_iter().map(|(a, _)| a).collect(), at: now });
    }

    /// The games' reports settled a match. Its fight is the latest under way of both its players; if that one has more
    /// than two players, nothing is told (only matches of two are settled, so far).
    pub fn ended(&self, s: Settled, now: Instant) {
        // (a quitter the results never knew the gamertag of goes by the account id there: not told)
        if s.players.len() != 2 || s.players.iter().any(|p| p.name.is_empty() || p.name == p.account) {
            return;
        }
        let mut inner = locked(&self.inner);
        let of_both = |o: &Open| s.players.iter().all(|p| o.accounts.contains(&p.account));
        let found = inner
            .open
            .iter()
            .rposition(|o| now.saturating_duration_since(o.at) < RESULT_WITHIN && of_both(o));
        let (fight, kind) = match found {
            Some(i) if inner.open[i].accounts.len() > 2 => return,
            Some(i) => {
                let o = inner.open.remove(i);
                (o.fight, o.kind)
            }
            None => {
                inner.next_fight += 1;
                let kind = match s.mode.as_str() {
                    "arena" => "arena",
                    "room" => "room",
                    _ => "quickplay",
                };
                (inner.next_fight, kind)
            }
        };
        let players: Vec<Value> = s
            .players
            .iter()
            .map(|p| {
                json!({"name": p.name, "slot": p.slot, "fighter": p.fighter, "fighterName": fighter_name(&p.fighter),
                    "stocks": p.stocks, "place": p.place, "won": p.won, "quit": p.quit})
            })
            .collect();
        let event = json!({"fight": fight, "at": unix_ms(), "type": "ended", "kind": kind, "players": players,
            "seconds": s.seconds});
        Self::push(&mut inner, event);
    }

    /// The Online mode's matches under way now: those not told of yet are, with the gamertags `name` gives.
    fn under_way(&self, going: Vec<((u32, u64), &'static str, Vec<String>)>, name: impl Fn(&str) -> Option<String>) {
        let now = Instant::now();
        let fresh: Vec<_> = {
            let mut inner = locked(&self.inner);
            let listed: HashSet<(u32, u64)> = going.iter().map(|(k, _, _)| *k).collect();
            inner.told.retain(|k| listed.contains(k)); // (a room no longer under way is forgotten)
            going.into_iter().filter(|(k, _, _)| !inner.told.contains(k)).collect()
        };
        for (key, kind, accounts) in fresh {
            let players: Vec<(String, String)> =
                accounts.into_iter().filter_map(|a| name(&a).map(|n| (a, n))).collect();
            if players.len() >= 2 {
                locked(&self.inner).told.insert(key);
                self.started(kind, players, now);
            }
        }
    }

    /// The events after `after` (all kept if none), at most a page of them, oldest first.
    pub fn page(&self, after: Option<u64>) -> Value {
        let inner = locked(&self.inner);
        let after = after.unwrap_or(0);
        let events: Vec<&Value> =
            inner.events.iter().filter(|e| e["id"].as_u64().is_some_and(|id| id > after)).take(PAGE).collect();
        let next = events.last().and_then(|e| e["id"].as_u64()).unwrap_or(after.min(inner.next_id));
        json!({"run": self.run, "next": next, "events": events})
    }

    /// Looks at the lobby, the Online mode and the results for good.
    pub async fn keep(self: Arc<Self>, lobby: Arc<Mutex<Lobby>>, online: Arc<Online>) {
        let mut every = tokio::time::interval(EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            let now = Instant::now();
            // the lobby's Quickplay matches that got together
            let fought = locked(&lobby).take_fought();
            for [host, guest] in fought {
                self.started("quickplay", vec![host, guest], now);
            }
            // the Online mode's (the lobby's lock is not held: the NEX server's is taken first)
            let going = online.under_way();
            let names: HashMap<String, String> = {
                let lobby = locked(&lobby);
                let accounts: HashSet<&String> = going.iter().flat_map(|(_, _, a)| a).collect();
                accounts.into_iter().filter_map(|a| lobby.name_of(a).map(|n| (a.clone(), n))).collect()
            };
            self.under_way(going, |a| names.get(a).cloned());
            // the results
            let results = online.results();
            let settled = tokio::task::spawn_blocking(move || locked(&results).take_settled()).await.unwrap_or_default();
            for s in settled {
                self.ended(s, Instant::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opensmashmp_rules::Fought;

    fn who(n: &str) -> (String, String) {
        (format!("acc-{n}"), n.to_string())
    }

    fn fought(n: &str, slot: usize, fighter: &str, won: bool, quit: bool) -> Fought {
        let (account, name) = who(n);
        let (stocks, place) = if won { (2, 1) } else { (0, 2) };
        Fought { account, name, slot, fighter: fighter.into(), stocks, place, won, quit }
    }

    #[test]
    fn a_fight_starts_and_ends() {
        let f = Fights::default();
        let now = Instant::now();
        f.started("quickplay", vec![who("Ann"), who("Bee")], now);
        f.started("quickplay", vec![who("Cy")], now); // (one player: nothing)
        let s = Settled { mode: "quickplay".into(), seconds: 143, players: vec![
            fought("Ann", 0, "mario", true, false), fought("Bee", 1, "fox", false, true)] };
        f.ended(s, now);
        let v = f.page(None);
        assert_eq!(v["run"].as_str().unwrap().len(), 16);
        assert_eq!(v["next"], 2);
        let e = v["events"].as_array().unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!((e[0]["id"].as_u64(), e[0]["fight"].as_u64(), e[0]["type"].as_str()), (Some(1), Some(1), Some("started")));
        assert_eq!(e[0]["players"], json!([{"name": "Ann", "slot": 0}, {"name": "Bee", "slot": 1}]));
        assert_eq!((e[1]["fight"].as_u64(), e[1]["type"].as_str(), e[1]["seconds"].as_i64()), (Some(1), Some("ended"), Some(143)));
        assert_eq!(e[1]["players"][0], json!({"name": "Ann", "slot": 0, "fighter": "mario", "fighterName": "Mario",
            "stocks": 2, "place": 1, "won": true, "quit": false}));
        assert_eq!((e[1]["players"][1]["fighterName"].as_str(), e[1]["players"][1]["quit"].as_bool()), (Some("Fox"), Some(true)));
        assert!(!v.to_string().contains("acc-"), "no account id");
        // after the last: nothing, and the same next
        assert_eq!(f.page(Some(2)), json!({"run": v["run"], "next": 2, "events": []}));
        assert_eq!(f.page(Some(1))["events"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn an_arena_of_four_tells_no_end_and_an_unknown_end_gets_its_own_fight() {
        let f = Fights::default();
        let now = Instant::now();
        f.started("arena", vec![who("Ann"), who("Bee"), who("Cy"), who("Dee")], now);
        let s = |a, b| Settled { mode: "arena".into(), seconds: 90, players: vec![
            fought(a, 0, "kirby", true, false), fought(b, 1, "ness", false, false)] };
        f.ended(s("Ann", "Bee"), now);
        assert_eq!(f.page(None)["next"], 1, "no end for a fight of four");
        f.ended(s("Eve", "Fay"), now);
        let e = f.page(Some(1));
        assert_eq!((e["events"][0]["fight"].as_u64(), e["events"][0]["kind"].as_str()), (Some(2), Some("arena")));
        // a player known only by the account id
        let mut nameless = s("Gil", "Hal");
        nameless.players[1].name = nameless.players[1].account.clone();
        f.ended(nameless, now);
        assert_eq!(f.page(None)["next"], 2, "no account id ever");
    }

    #[test]
    fn the_online_modes_matches_are_told_once() {
        let f = Fights::default();
        let names = |a: &str| a.strip_prefix("acc-").map(String::from);
        let going = || vec![((7, 100), "arena", vec!["acc-Ann".to_string(), "acc-Bee".to_string()])];
        f.under_way(going(), names);
        f.under_way(going(), names);
        assert_eq!(f.page(None)["next"], 1);
        // the room's next match is another fight; one nobody knows the name of is not told
        f.under_way(vec![((7, 200), "arena", vec!["acc-Ann".into(), "gone".into()])], names);
        f.under_way(vec![((7, 300), "arena", vec!["acc-Ann".into(), "acc-Cy".into()])], names);
        let v = f.page(Some(1));
        assert_eq!(v["events"].as_array().unwrap().len(), 1);
        assert_eq!(v["events"][0]["players"][1]["name"], "Cy");
    }

    #[test]
    fn the_ring_keeps_the_last_and_pages() {
        let f = Fights::default();
        for _ in 0..KEPT + 20 {
            f.started("quickplay", vec![who("Ann"), who("Bee")], Instant::now());
        }
        let v = f.page(None);
        assert_eq!(v["events"].as_array().unwrap().len(), PAGE);
        assert_eq!(v["events"][0]["id"], 21, "the oldest went");
        assert_eq!(v["next"], 20 + PAGE as u64);
    }
}
