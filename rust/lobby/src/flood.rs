// SPDX-License-Identifier: GPL-3.0-or-later
//! Flooding (Alex, 2026-12-21: the same rule in every Infinity game, as NobodyPlaysLonelyNow has it for NEX). Every call
//! a player makes of this server (lobby requests, HTTP, sign-in) goes into one bucket of [`BURST`], refilled at
//! [`PER_SEC`] calls a second: a game's own are 1 to 5 a second. Before sign-in, calls are counted by address. A caller
//! whose bucket stays empty for [`SUSTAIN`] is flooding; that episode ends when the bucket is back above [`RECOVERED`].
//!
//! [`Mode::Watch`] only logs it; [`Mode::Enforce`] refuses the calls over the budget and kicks a flooding player, who is
//! then timed out: [`TIMEOUTS`] by strike within [`STRIKES_FOR`] (the third on is for staff to review). In memory only.
//!
//! What is not counted: the game traffic the relay carries (a match's 60 packets a second), and a datagram that does not
//! prove its sender (a UDP address can be made up: one must never get somebody else timed out).

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const BURST: f64 = 300.0;
pub const PER_SEC: f64 = 10.0;
pub const SUSTAIN: Duration = Duration::from_secs(30);
pub const RECOVERED: f64 = 150.0;
pub const TIMEOUTS: [Duration; 3] = [Duration::from_secs(600), Duration::from_secs(3600), Duration::from_secs(86_400)];
pub const STRIKES_FOR: Duration = Duration::from_secs(86_400);
/// The methods told apart in an episode, at most.
const METHODS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Off,
    #[default]
    Watch,
    Enforce,
}

impl std::str::FromStr for Mode {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        match s.trim() {
            "off" => Ok(Mode::Off),
            "watch" => Ok(Mode::Watch),
            "enforce" => Ok(Mode::Enforce),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Episode {
    pub secs: f64,
    pub calls: u64,
    /// The busiest methods, most calls first (at most 3).
    pub top: Vec<(&'static str, u64)>,
}

impl Episode {
    pub fn per_sec(&self) -> f64 {
        if self.secs > 0.0 {
            self.calls as f64 / self.secs
        } else {
            self.calls as f64
        }
    }
    pub fn shown_top(&self) -> String {
        self.top.iter().map(|(m, n)| format!("{m}: {n}")).collect::<Vec<_>>().join(", ")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Flooding {
    No,
    /// Over the budget.
    Over,
    /// Over it for [`SUSTAIN`]: once an episode.
    Sustained(Episode),
    /// A sustained episode is over.
    Ended(Episode),
}

struct Tracker {
    tokens: f64,
    at: Instant,
    dry_since: Option<Instant>,
    calls: u64,
    methods: HashMap<&'static str, u64>,
    sustained: bool,
}

impl Tracker {
    fn new(tokens: f64, at: Instant) -> Self {
        Tracker { tokens, at, dry_since: None, calls: 0, methods: HashMap::new(), sustained: false }
    }
    fn episode(&self, now: Instant) -> Episode {
        let mut top: Vec<(&'static str, u64)> = self.methods.iter().map(|(m, n)| (*m, *n)).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        top.truncate(3);
        let secs = self.dry_since.map_or(0.0, |s| now.saturating_duration_since(s).as_secs_f64());
        Episode { secs, calls: self.calls, top }
    }
}

/// Buckets, strikes and timeouts, by caller ("account …" or "ip …").
#[derive(Default)]
pub struct Flood {
    callers: HashMap<String, Tracker>,
    strikes: HashMap<String, Vec<Instant>>,
    timeouts: HashMap<String, Instant>,
}

impl Flood {
    /// One call of `who`'s.
    pub fn call(&mut self, who: &str, method: &'static str, now: Instant) -> Flooding {
        if !self.callers.contains_key(who) {
            self.callers.insert(who.to_string(), Tracker::new(BURST, now));
        }
        let t = self.callers.get_mut(who).expect("just put in");
        let gained = now.saturating_duration_since(t.at).as_secs_f64() * PER_SEC;
        (t.tokens, t.at) = ((t.tokens + gained).min(BURST), now);
        let mut ended = None;
        if t.dry_since.is_some() && t.tokens >= RECOVERED {
            if t.sustained {
                ended = Some(t.episode(now));
            }
            *t = Tracker::new(t.tokens, now);
        }
        let took = t.tokens >= 1.0;
        if took {
            t.tokens -= 1.0;
        } else if t.dry_since.is_none() {
            t.dry_since = Some(now);
        }
        if t.dry_since.is_some() {
            t.calls += 1;
            if t.methods.len() < METHODS || t.methods.contains_key(method) {
                *t.methods.entry(method).or_default() += 1;
            }
        }
        if let Some(e) = ended {
            return Flooding::Ended(e);
        }
        match t.dry_since {
            Some(since) if !took && !t.sustained && now.saturating_duration_since(since) >= SUSTAIN => {
                t.sustained = true;
                Flooding::Sustained(t.episode(now))
            }
            _ if !took => Flooding::Over,
            _ => Flooding::No,
        }
    }

    /// `who` is kicked: its strike within a day, and how long it is timed out.
    pub fn kick(&mut self, who: &str, now: Instant) -> (usize, Duration) {
        let strikes = self.strikes.entry(who.to_string()).or_default();
        strikes.retain(|at| now.saturating_duration_since(*at) < STRIKES_FOR);
        strikes.push(now);
        let strike = strikes.len();
        let timeout = TIMEOUTS[(strike - 1).min(TIMEOUTS.len() - 1)];
        self.timeouts.insert(who.to_string(), now + timeout);
        self.callers.remove(who);
        (strike, timeout)
    }

    /// How long `who` is still timed out, if it is.
    pub fn timed_out(&self, who: &str, now: Instant) -> Option<Duration> {
        self.timeouts.get(who).map(|until| until.saturating_duration_since(now)).filter(|left| !left.is_zero())
    }

    /// Forgets the callers with a full bucket, and strikes and timeouts that are over.
    pub fn sweep(&mut self, now: Instant) {
        let full = |t: &Tracker| t.tokens + now.saturating_duration_since(t.at).as_secs_f64() * PER_SEC >= BURST;
        self.callers.retain(|_, t| t.dry_since.is_some() || !full(t));
        self.strikes.retain(|_, s| s.iter().any(|at| now.saturating_duration_since(*at) < STRIKES_FOR));
        self.timeouts.retain(|_, until| *until > now);
    }

    #[cfg(test)]
    pub(crate) fn callers(&self) -> usize {
        self.callers.len()
    }

    /// Whether `who` is in a sustained episode now.
    #[cfg(test)]
    pub(crate) fn sustained(&self, who: &str) -> bool {
        self.callers.get(who).is_some_and(|t| t.sustained)
    }
}

/// "10 min", "1 h", "24 h": how long, for a player to read.
pub fn shown(d: Duration) -> String {
    let mins = d.as_secs().div_ceil(60).max(1);
    if mins < 60 {
        format!("{mins} min")
    } else {
        format!("{} h", mins.div_ceil(60))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `per_sec` calls a second for `secs` from `from` seconds on: the first that is more than over the budget.
    fn run(f: &mut Flood, who: &str, start: Instant, per_sec: f64, from: f64, secs: f64) -> Option<(f64, Flooding)> {
        (0..(per_sec * secs) as usize).map(|i| from + i as f64 / per_sec).find_map(|t| {
            match f.call(who, "list", start + Duration::from_secs_f64(t)) {
                Flooding::No | Flooding::Over => None,
                v => Some((t, v)),
            }
        })
    }

    #[test]
    fn a_games_own_calls_never_flood_and_a_flood_is_caught() {
        let (mut f, start) = (Flood::default(), Instant::now());
        assert_eq!(run(&mut f, "a", start, 70.0, 0.0, 1.0), None, "connecting");
        assert_eq!(run(&mut f, "a", start, 17.0, 1.0, 10.0), None, "a burst");
        assert_eq!(run(&mut f, "a", start, 5.0, 11.0, 3600.0), None, "5/s for an hour");
        let (t, v) = run(&mut f, "b", start, 40.0, 0.0, 120.0).expect("40/s floods");
        assert!((35.0..50.0).contains(&t), "caught at {t}");
        assert!(matches!(&v, Flooding::Sustained(e) if e.top == [("list", e.calls)] && e.per_sec() > 30.0), "{v:?}");
        let later = start + Duration::from_secs_f64(t + 20.0);
        assert!(matches!(f.call("b", "ping", later), Flooding::Ended(_)), "quiet for 20 s: over");
        assert_eq!(f.call("b", "ping", later), Flooding::No);
        assert_eq!(run(&mut f, "c", start, 15.0, 0.0, 9.0 * 60.0).map(|(t, _)| t.round()), Some(90.0), "15/s");
    }

    #[test]
    fn kicks_escalate_and_end() {
        let (mut f, start) = (Flood::default(), Instant::now());
        let at = |s: u64| start + Duration::from_secs(s);
        assert_eq!(f.kick("a", at(0)), (1, TIMEOUTS[0]));
        assert_eq!(f.timed_out("a", at(599)), Some(Duration::from_secs(1)));
        assert_eq!(f.timed_out("a", at(600)), None);
        assert_eq!(f.kick("a", at(700)), (2, TIMEOUTS[1]));
        assert_eq!(f.kick("a", at(5000)), (3, TIMEOUTS[2]));
        assert_eq!(f.kick("a", at(9000)), (4, TIMEOUTS[2]));
        assert_eq!(f.kick("a", at(200_000)), (1, TIMEOUTS[0]), "a day later");
        f.call("b", "list", at(0));
        f.sweep(at(10_000_000));
        assert!(f.timed_out("a", at(10_000_000)).is_none() && f.strikes.is_empty() && f.callers() == 0);
    }

    #[test]
    fn modes_and_times() {
        assert_eq!(
            ["off", "watch", " enforce\n"].map(|m| m.parse::<Mode>()),
            [Ok(Mode::Off), Ok(Mode::Watch), Ok(Mode::Enforce)]
        );
        assert!("yes".parse::<Mode>().is_err());
        let s = |secs| shown(Duration::from_secs(secs));
        assert_eq!([s(600), s(599), s(3600), s(86_400), s(1)], ["10 min", "10 min", "1 h", "24 h", "1 min"]);
    }
}
