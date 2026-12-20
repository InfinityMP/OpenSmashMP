// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from OpenSmash-Ultimate's tools/ssbu_online_lobby.py and tools/nex/server.py. Changed for OpenSmashMP in
// December 2026.
//! The lobby's side of the game's own Online mode. The game server itself is elsewhere (NEX, over TCP); it knows players
//! by their address on the virtual network, and here is what it needs of the lobby: who is at an address, who left, and
//! at which port a player's game talks to the others. The NAT check the game makes first is answered here too.

use std::net::IpAddr;

use crate::wire::{Out, DATA, GATEWAY, NAT_CHECK_SECOND};
use crate::{Lobby, Part};

/// The NAT check's ports, at both of the server's addresses.
const NAT_CHECK: [u16; 2] = [10025, 10125];
const NAT_CHECK_SIZE: usize = 16;
/// Where a game keeps its router's port open. Nothing answers.
const KEEPALIVE: u16 = 33335;
/// What every packet between two games starts with.
const PIA: [u8; 4] = [0x32, 0xab, 0x98, 0x64];

/// Who is at a virtual address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seat {
    pub account: String,
    pub name: String,
    /// Two players meet only when this is the same: their game's build, mods and lobby code.
    pub partition: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Left(u32),
    /// The player's game talks to the others from this port.
    PlaysOn(u32, u16),
}

/// Whether the game server has put two players in one match.
pub type Together = Box<dyn FnMut(u32, u32) -> bool + Send>;

impl Part {
    fn bytes(&self) -> Vec<u8> {
        let mut b = vec![self.version];
        b.extend(self.sim.to_be_bytes());
        b.extend((self.mods.len() as u32).to_be_bytes());
        b.extend(self.mods.iter().flat_map(|m| m.to_be_bytes()));
        b.extend((self.build.len() as u32).to_be_bytes());
        b.extend(&self.build);
        b.extend(self.code.as_bytes());
        b
    }
}

impl Lobby {
    pub fn set_together(&mut self, together: Together) {
        self.together = Some(together);
    }

    /// What happened since the last call.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// The player at virtual address `ip`, if it joined from `host`.
    pub fn seat(&self, ip: u32, host: IpAddr) -> Option<Seat> {
        let c = self.clients.get(&ip).filter(|c| c.verified && c.at.ip().to_canonical() == host.to_canonical())?;
        Some(Seat { account: c.account.clone(), name: c.name.clone(), partition: c.part.bytes() })
    }

    /// Whether the game server has `a` and `b` in one match.
    pub(crate) fn together(&mut self, a: u32, b: u32) -> bool {
        a != b && self.clients.contains_key(&b) && self.together.as_mut().is_some_and(|f| f(a, b))
    }

    /// A datagram to the server itself. NAT check: the question is its kind (101, 102, 103) and zeros; the answer the
    /// kind, the port and address it came from (here nobody is behind a router) and zero, from where it was asked, but
    /// for 102: from the other port.
    pub(crate) fn on_server(&mut self, ip: u32, to: u32, sport: u16, dport: u16, body: &[u8]) {
        let c = self.clients.get_mut(&ip).expect("a player");
        if let Some(i) = NAT_CHECK.iter().position(|p| *p == dport) {
            let Some(question) = body.get(..NAT_CHECK_SIZE) else { return };
            let kind = u32::from_be_bytes(question[..4].try_into().expect("4 bytes"));
            let from = match kind {
                101 | 103 => dport,
                102 => NAT_CHECK[1 - i],
                _ => return,
            };
            let answer = Out::new(c.version, DATA).u32(to).u32(ip).u16(from).u16(sport);
            let answer = answer.u32(kind).u32(sport.into()).u32(ip).u32(0).done();
            self.to(ip, answer);
        } else if to == GATEWAY && dport == KEEPALIVE && body.starts_with(&PIA) {
            // (every time: the game server forgets it when the game signs in again)
            self.events.push(Event::PlaysOn(ip, sport));
        }
    }
}

/// Whether a virtual address is the server's.
pub(crate) fn is_server(ip: u32) -> bool {
    ip == GATEWAY || ip == NAT_CHECK_SECOND
}
