// SPDX-License-Identifier: GPL-3.0-or-later
//! A game's report of a match it played, and what the match is worth.

use serde::Deserialize;

pub const PLAYED: u32 = 50;
pub const WON: u32 = 50;
const STOCK: u32 = 10;
const WINNER_STOCKS: u32 = 30;
const LOSER_STOCKS: u32 = 20;
/// The shortest match that gives points, in seconds.
pub const MIN_SECONDS: u64 = 60;

/// The fighters a report may name: OpenSmash's keys (runtime/net_discord_core.c, KEYS and PARTS).
const FIGHTERS: &str = "
mario donkey link samus samusd yoshi kirby fox pikachu luigi ness captain purin peach daisy koopa ice_climber sheik zelda
mariod pichu falco marth lucina younglink ganon mewtwo roy chrom gamewatch metaknight pit pitb szerosuit wario snake ike
ptrainer diddy lucas sonic dedede pikmin lucario robot toonlink wolf murabito rockman wiifit rosetta littlemac gekkouga
palutena pacman reflet shulk koopajr duckhunt ryu ken cloud kamui bayonetta richter inkling ridley krool simon shizue
gaogaen miifighter miiswordsman miigunner packun jack brave buddy dolly master tantan pickel edge element demon trail
popo nana pzenigame pfushigisou plizardon ptrainer_low eflame elight eflame_first eflame_only elight_first elight_only
flame_first light_first";

/// A fighter's name as players know it, from its key; the key itself if it is not known.
pub fn fighter_name(key: &str) -> &str {
    match key {
        "mario" => "Mario",
        "donkey" => "Donkey Kong",
        "link" => "Link",
        "samus" => "Samus",
        "samusd" => "Dark Samus",
        "yoshi" => "Yoshi",
        "kirby" => "Kirby",
        "fox" => "Fox",
        "pikachu" => "Pikachu",
        "luigi" => "Luigi",
        "ness" => "Ness",
        "captain" => "Captain Falcon",
        "purin" => "Jigglypuff",
        "peach" => "Peach",
        "daisy" => "Daisy",
        "koopa" => "Bowser",
        "ice_climber" | "popo" | "nana" => "Ice Climbers",
        "sheik" => "Sheik",
        "zelda" => "Zelda",
        "mariod" => "Dr. Mario",
        "pichu" => "Pichu",
        "falco" => "Falco",
        "marth" => "Marth",
        "lucina" => "Lucina",
        "younglink" => "Young Link",
        "ganon" => "Ganondorf",
        "mewtwo" => "Mewtwo",
        "roy" => "Roy",
        "chrom" => "Chrom",
        "gamewatch" => "Mr. Game & Watch",
        "metaknight" => "Meta Knight",
        "pit" => "Pit",
        "pitb" => "Dark Pit",
        "szerosuit" => "Zero Suit Samus",
        "wario" => "Wario",
        "snake" => "Snake",
        "ike" => "Ike",
        "ptrainer" | "ptrainer_low" => "Pokémon Trainer",
        "pzenigame" => "Squirtle",
        "pfushigisou" => "Ivysaur",
        "plizardon" => "Charizard",
        "diddy" => "Diddy Kong",
        "lucas" => "Lucas",
        "sonic" => "Sonic",
        "dedede" => "King Dedede",
        "pikmin" => "Olimar",
        "lucario" => "Lucario",
        "robot" => "R.O.B.",
        "toonlink" => "Toon Link",
        "wolf" => "Wolf",
        "murabito" => "Villager",
        "rockman" => "Mega Man",
        "wiifit" => "Wii Fit Trainer",
        "rosetta" => "Rosalina & Luma",
        "littlemac" => "Little Mac",
        "gekkouga" => "Greninja",
        "palutena" => "Palutena",
        "pacman" => "Pac-Man",
        "reflet" => "Robin",
        "shulk" => "Shulk",
        "koopajr" => "Bowser Jr.",
        "duckhunt" => "Duck Hunt",
        "ryu" => "Ryu",
        "ken" => "Ken",
        "cloud" => "Cloud",
        "kamui" => "Corrin",
        "bayonetta" => "Bayonetta",
        "inkling" => "Inkling",
        "ridley" => "Ridley",
        "simon" => "Simon",
        "richter" => "Richter",
        "krool" => "King K. Rool",
        "shizue" => "Isabelle",
        "gaogaen" => "Incineroar",
        "packun" => "Piranha Plant",
        "jack" => "Joker",
        "brave" => "Hero",
        "buddy" => "Banjo & Kazooie",
        "dolly" => "Terry",
        "master" => "Byleth",
        "tantan" => "Min Min",
        "pickel" => "Steve",
        "edge" => "Sephiroth",
        "eflame" | "eflame_first" | "eflame_only" | "flame_first" => "Pyra",
        "elight" | "elight_first" | "elight_only" | "light_first" => "Mythra",
        "element" => "Pyra/Mythra",
        "demon" => "Kazuya",
        "trail" => "Sora",
        "miifighter" => "Mii Brawler",
        "miiswordsman" => "Mii Swordfighter",
        "miigunner" => "Mii Gunner",
        other => other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Quickplay,
    Arena,
    Room,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Quickplay, Mode::Arena, Mode::Room];
    pub fn name(self) -> &'static str {
        match self {
            Mode::Quickplay => "quickplay",
            Mode::Arena => "arena",
            Mode::Room => "room",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Netcode {
    Rollback,
    Game,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Via {
    Eos,
    Lobby,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum End {
    Normal,
    Time,
    Left,
}

impl End {
    pub fn name(self) -> &'static str {
        match self {
            End::Normal => "normal",
            End::Time => "time",
            End::Left => "left",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fighter {
    pub fighter: String,
    /// Stocks left.
    pub stocks: u32,
    /// 1 or 2; 0 when there is none.
    pub place: u8,
}

/// How a match of two ended: what both games must say alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub end: End,
    /// The slot of the player who left.
    pub left: Option<usize>,
    pub stock_start: u32,
    pub players: [Fighter; 2],
}

impl Match {
    /// The winner's slot; None for a tie. A match somebody left is won by the other only when `quit_seen`: the server
    /// saw the one who left drop.
    pub fn winner(&self, quit_seen: bool) -> Option<usize> {
        match (self.end, self.players[0].place, self.players[1].place) {
            (End::Normal | End::Time, 1, 2) => Some(0),
            (End::Normal | End::Time, 2, 1) => Some(1),
            (End::Left, _, _) if quit_seen => self.left.map(|l| 1 - l),
            _ => None,
        }
    }

    /// What it is worth to the player in `slot`, before the day's bonus and limits ([`Self::winner`] for `quit_seen`).
    pub fn points(&self, slot: usize, quit_seen: bool) -> u32 {
        if self.left == Some(slot) {
            return 0;
        }
        let Some(won) = self.winner(quit_seen) else { return PLAYED };
        let kept = self.players[won].stocks.min(self.stock_start);
        if won == slot {
            PLAYED + WON + WINNER_STOCKS.min(STOCK * kept)
        } else {
            PLAYED + LOSER_STOCKS.min(STOCK * (self.stock_start - kept))
        }
    }
}

/// A report that can give points: the reporter's slot, and the match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub slot: usize,
    pub ended: Match,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// 16 lower-case hex digits, the same from every game of the match.
    pub id: String,
    /// The id is this match's alone. Not exact: it is the players' and the mode's, and their next match has it too.
    pub exact: bool,
    pub mode: Mode,
    pub seconds: u64,
    pub ranked: bool,
    /// None when the match can give no points.
    pub claim: Option<Claim>,
}

// What the game sends.
#[derive(Deserialize)]
struct Body {
    data: String,
}

#[derive(Deserialize)]
struct Data {
    id: String,
    mode: Mode,
    players: u8,
    seconds: u64,
    ranked: bool,
    exact: bool,
    #[allow(dead_code)] // (read to refuse what is not a report)
    net: Netcode,
    #[allow(dead_code)]
    via: Via,
    #[serde(default)]
    mastery: serde_json::Value,
}

#[derive(Deserialize)]
struct Mastery {
    v: u32,
    me: usize,
    end: End,
    left: i8,
    stock_start: u32,
    players: [Row; 2],
}

#[derive(Deserialize)]
struct Row {
    slot: usize,
    fighter: String,
    stocks: u32,
    place: u8,
}

impl Mastery {
    fn claim(self) -> Option<Claim> {
        let rows_ok = self.players.iter().enumerate().all(|(slot, p)| {
            p.slot == slot
                && p.stocks <= 99
                && p.place <= 2
                && !p.fighter.is_empty()
                && FIGHTERS.split_whitespace().any(|f| f == p.fighter)
        });
        // (a fight cut off, with nobody named, says nothing of anyone)
        let left_ok = (-1..=1).contains(&self.left) && (self.end == End::Left) == (self.left >= 0);
        if self.v != 1 || self.me > 1 || self.stock_start > 99 || !rows_ok || !left_ok {
            return None;
        }
        let players = self.players.map(|p| Fighter { fighter: p.fighter, stocks: p.stocks, place: p.place });
        let left = usize::try_from(self.left).ok();
        Some(Claim { slot: self.me, ended: Match { end: self.end, left, stock_start: self.stock_start, players } })
    }
}

impl Report {
    /// The report in a POST /match/played body, `{"data": "<a report's JSON>", ...}`; None when it is not one.
    pub fn from_body(body: &[u8]) -> Option<Self> {
        Self::parse(&serde_json::from_slice::<Body>(body).ok()?.data)
    }

    pub fn parse(data: &str) -> Option<Self> {
        let d: Data = serde_json::from_str(data).ok()?;
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if d.id.len() != 16 || !d.id.bytes().all(hex) || !(2..=8).contains(&d.players) {
            return None;
        }
        let pays = d.players == 2 && d.mode != Mode::Room && d.seconds >= MIN_SECONDS;
        let claim = serde_json::from_value::<Mastery>(d.mastery).ok().and_then(Mastery::claim).filter(|_| pays);
        Some(Report { id: d.id, exact: d.exact, mode: d.mode, seconds: d.seconds, ranked: d.ranked, claim })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::{json, Value};

    type Side = (&'static str, u32, u8);
    pub const A: Side = ("mario", 2, 1);
    pub const B: Side = ("fox", 0, 2);

    pub fn result(me: usize, end: &str, left: i8, start: u32, a: Side, b: Side) -> Value {
        let row = |slot: usize, (f, s, p): Side| json!({"slot": slot, "fighter": f, "stocks": s, "place": p});
        json!({"v": 1, "me": me, "end": end, "left": left, "stock_start": start, "players": [row(0, a), row(1, b)]})
    }

    /// A report as the game writes it, with `changes` made to it.
    pub fn report(n: u32, mastery: Value, changes: Value) -> Report {
        let mut d = json!({"id": format!("{n:016x}"), "mode": "quickplay", "players": 2, "seconds": 180, "ranked": false,
            "net": "rollback", "via": "lobby", "exact": true, "mastery": mastery});
        for (k, v) in changes.as_object().unwrap() {
            d[k] = v.clone();
        }
        Report::from_body(json!({"player": "x", "data": d.to_string()}).to_string().as_bytes()).expect("a report")
    }

    fn worth(end: &str, left: i8, start: u32, a: Side, b: Side) -> (u32, u32) {
        let m = report(1, result(0, end, left, start, a, b), json!({})).claim.expect("a claim").ended;
        (m.points(0, false), m.points(1, false))
    }

    #[test]
    fn a_quit_the_server_saw_is_a_win() {
        let m = report(1, result(0, "left", 1, 3, ("mario", 2, 0), ("fox", 3, 0)), json!({})).claim.unwrap().ended;
        assert_eq!((m.winner(true), m.points(0, true), m.points(1, true)), (Some(0), 120, 0));
        assert_eq!((m.winner(false), m.points(0, false)), (None, 50), "not seen: only played");
    }

    #[test]
    fn formula() {
        assert_eq!(worth("normal", -1, 3, A, B), (120, 60));
        assert_eq!(worth("normal", -1, 5, ("mario", 0, 2), ("fox", 5, 1)), (50, 130));
        assert_eq!(worth("normal", -1, 5, ("mario", 0, 2), ("fox", 1, 1)), (70, 110));
        assert_eq!(worth("time", -1, 0, ("mario", 0, 1), ("fox", 0, 2)), (100, 50));
        assert_eq!(worth("time", -1, 3, ("mario", 2, 0), ("fox", 2, 0)), (50, 50));
        assert_eq!(worth("left", 1, 3, A, B), (50, 0));
    }

    #[test]
    fn not_a_result() {
        let good = result(0, "normal", -1, 3, A, B);
        let with = |k: &str, v: Value| {
            let mut m = good.clone();
            m[k] = v;
            m
        };
        let rows = good["players"].as_array().unwrap().clone();
        let first = |k: &str, v: Value| {
            let mut m = good.clone();
            m["players"][0][k] = v;
            m
        };
        let bad = [
            Value::Null,
            json!([]),
            json!("x"),
            json!({}),
            with("me", json!(2)),
            with("me", json!(-1)),
            with("me", json!(true)),
            with("end", json!("won")),
            with("left", json!(1)),
            with("end", json!("left")),
            with("stock_start", json!(100)),
            with("stock_start", json!(-1)),
            with("stock_start", json!(3.0)),
            first("fighter", json!("")),
            first("fighter", json!("MARIO")),
            first("fighter", json!("nobody")),
            first("fighter", json!("mario donkey")),
            first("fighter", json!(["mario"])),
            first("stocks", json!(-1)),
            first("place", json!(3)),
            with("v", json!(2)),
            with("players", json!([rows[0]])),
            with("players", json!([1, 2])),
            with("players", json!([rows[1], rows[0]])),
        ];
        for m in bad {
            assert_eq!(report(1, m.clone(), json!({})).claim, None, "{m}");
        }
    }

    #[test]
    fn matches_that_do_not_pay() {
        for changes in [json!({"seconds": 59}), json!({"mode": "room"}), json!({"players": 3})] {
            assert_eq!(report(1, result(0, "normal", -1, 3, A, B), changes).claim, None);
        }
        assert!(report(1, result(0, "normal", -1, 3, A, B), json!({"mode": "arena", "seconds": 60})).claim.is_some());
    }

    #[test]
    fn not_a_report() {
        for body in ["", "{}", "[]", "\u{20ac}", r#"{"data":"{}"}"#, r#"{"data":1}"#] {
            assert_eq!(Report::from_body(body.as_bytes()), None);
        }
        let good = json!({"id": "00000000000000aa", "mode": "room", "players": 4, "seconds": 5, "ranked": false,
            "net": "game", "via": "eos", "exact": false});
        assert!(Report::parse(&good.to_string()).is_some());
        for (k, v) in [
            ("id", json!("00000000000000AA")),
            ("id", json!("aa")),
            ("mode", json!("x")),
            ("players", json!(1)),
            ("players", json!(9)),
            ("seconds", json!(-1)),
            ("ranked", json!(1)),
            ("net", json!("x")),
            ("via", Value::Null),
        ] {
            let mut d = good.clone();
            d[k] = v;
            assert_eq!(Report::parse(&d.to_string()), None, "{d}");
        }
    }
}
