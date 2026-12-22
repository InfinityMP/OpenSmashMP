// SPDX-License-Identifier: GPL-3.0-or-later
//! What the list of servers says of this one, where players' launchers find it. The Infinity SDK signs it with the
//! server's own key and sends it every 30 seconds, and when it changed.
//!
//! It says how many players are in the lobby, and beside that: `rooms` and `playing` (the lobby's and Online mode's
//! together), `arenas`, `searching`, and `lobbyPort`, the UDP and TCP port the game plays on, at the server's host.

use std::sync::Arc;
use std::time::Duration;

use infinity::server::{Info, MetaValue, Server};
use opensmashmp_lobby::Status;
use tokio::sync::watch;
use tracing::warn;

use crate::online::Online;

pub struct Settings {
    pub name: String,
    pub region: String,
    pub capacity: u32,
    pub port: u16,
}

/// What the list says is counted here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Counts {
    players: usize,
    /// Rooms open: the Local Wireless rooms played online, and every arena, from the moment it opens (one player
    /// waiting in it is enough). The Discord bot's room alert reads this.
    rooms: usize,
    /// Of those, the Battle Arenas.
    arenas: usize,
    /// Players looking for a Quickplay match now.
    searching: usize,
    playing: usize,
}

impl Counts {
    /// What the lobby and the Online mode count.
    fn of(s: Status, online: &Online) -> Counts {
        let shown = online.shown();
        let arenas = shown.iter().filter(|r| r.kind == "arena").count();
        // (a Quickplay search of the Online mode waits alone in a room the search opened)
        let alone = shown.iter().filter(|r| r.kind == "quickplay" && r.state == "waiting" && r.players.len() == 1).count();
        let (_, online_playing) = online.playing();
        Counts { players: s.online, rooms: s.rooms + arenas, arenas, searching: s.searching + alone, playing: s.playing + online_playing }
    }
}

impl Settings {
    fn info(&self, c: Counts) -> Info {
        let details = [
            ("rooms", c.rooms),
            ("arenas", c.arenas),
            ("searching", c.searching),
            ("playing", c.playing),
            ("lobbyPort", self.port.into()),
        ];
        Info {
            name: self.name.clone(),
            region: self.region.clone(),
            players: c.players as u32,
            max: self.capacity,
            details: details.into_iter().map(|(k, n)| (k.into(), MetaValue::Int(n as i64))).collect(),
        }
    }

    /// Runs for good.
    pub async fn keep(self, server: Arc<Server>, status: watch::Receiver<Status>, online: Arc<Online>) {
        let mut every = tokio::time::interval(Duration::from_secs(1));
        let mut listed = true;
        loop {
            every.tick().await;
            let s = *status.borrow();
            let taken = server.announce(self.info(Counts::of(s, &online))) == infinity::code::OK;
            if listed && !taken {
                warn!("not listed: --name, --region or --endpoint is not one the list takes (a public https:// address)");
            }
            listed = taken;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_details_fit_what_players_can_read() {
        let s = Settings { name: "OpenSmashMP".into(), region: "sa-east".into(), capacity: 1000, port: 39421 };
        let most = 999_999;
        let i = s.info(Counts { players: 3, rooms: most, arenas: most, searching: most, playing: most });
        assert_eq!((i.players, i.max), (3, 1000));
        let text = serde_json::to_string(&i.details).unwrap();
        assert!(text.contains("\"lobbyPort\":39421") && text.len() <= infinity::listing::DATA, "{text}");
    }
}