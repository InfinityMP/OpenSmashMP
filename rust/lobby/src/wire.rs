// SPDX-License-Identifier: GPL-3.0-or-later
//! The bytes of protocol SN: message numbers, sizes, and what is read out of a packet. Every field is big-endian but
//! those of a NetworkInfo, which is the console's own. The layouts are in the reference, `tools/ssbu_relay.py`.

pub const V2: u8 = 2;
pub const V3: u8 = 3;

pub const JOIN: u8 = 1;
pub const WELCOME: u8 = 2;
pub const REJECT: u8 = 3;
pub const PING: u8 = 4;
pub const PONG: u8 = 5;
pub const DATA: u8 = 6;
pub const LEAVE: u8 = 8;
pub const LIST: u8 = 9;
pub const LISTING: u8 = 10;
pub const LIST_END: u8 = 11;
pub const PEERS: u8 = 12;
// Version 3 only.
pub const RB: u8 = 16;
pub const ROOMS: u8 = 17;
pub const ROOM_INFO: u8 = 18;
pub const ROOMS_END: u8 = 19;
pub const MATCH: u8 = 20;
pub const MATCH_STATE: u8 = 21;

/// WELCOME's flags: a lobby; and what version 3 has: the room browser, matchmaking, rollback messages.
pub const IS_LOBBY: u8 = 1;
pub const HAS_ROOMS: u8 = 4;
pub const HAS_MATCH: u8 = 8;
pub const HAS_RB: u8 = 16;

/// A REJECT's reasons.
pub const FULL: u8 = 1;
pub const OTHER_VERSION: u8 = 2;
pub const OTHER_GAME: u8 = 4;
pub const BAD_MODS: u8 = 5;
pub const TICKET: u8 = 7;
pub const LEVEL: u8 = 8;

pub const NAME: usize = 32;
pub const BUILD: usize = 40;
pub const JOIN_SIZE: usize = 4 + 8 + 2 * NAME + BUILD;
/// The shortest JOIN of any version (1 had no build).
pub const OLD_JOIN_SIZE: usize = 4 + 8 + 2 * NAME;
pub const PING_SIZE: usize = 4 + 8 + 8 + 8 + 2;
/// A PING of a game that can connect directly: what PEERS it has, its LAN address, and whether its player allows it.
pub const PING_EXT_SIZE: usize = PING_SIZE + 12;
const MODS: usize = 32;
const MOD_NAME: usize = 31;

pub const SUBNET: u32 = 0x0A0D_0000;
pub const BROADCASTS: [u32; 2] = [0x0A0D_FFFF, 0xFFFF_FFFF];
/// The game server's addresses on the virtual network: its own, and the NAT check's second one.
pub const GATEWAY: u32 = SUBNET + 1;
pub const NAT_CHECK_SECOND: u32 = SUBNET + 0xFFFE;

/// Local wireless's own messages, in DATA between two `LDN_PORT`s: 'L', kind, 0, 0, body.
pub const LDN_PORT: u16 = 65511;
pub const LM_ADVERTISE: u8 = 1;
pub const LM_JOIN: u8 = 2;
pub const LM_ACCEPT: u8 = 3;
pub const LM_REJECT: u8 = 4;
pub const LM_KEEP: u8 = 5;
pub const LM_LEAVE: u8 = 6;
pub const LM_GONE: u8 = 7;
pub const LM_KICK: u8 = 8;

/// A network's NetworkInfo, as the console lays it out (little-endian).
pub const INFO: usize = 0x480;
pub const INFO_SESSION: usize = 0x10;
pub const INFO_POLICY: usize = 0x62;
pub const INFO_MOST: usize = 0x66;
pub const INFO_COUNT: usize = 0x67;
pub const INFO_NODES: usize = 0x68;
const INFO_ADVERT_SIZE: usize = 0x26A;
pub const NODE: usize = 0x40;

pub type Session = [u8; 16];

pub fn u16_at(p: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([p[at], p[at + 1]])
}

pub fn u32_at(p: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([p[at], p[at + 1], p[at + 2], p[at + 3]])
}

pub fn u64_at(p: &[u8], at: usize) -> u64 {
    u64::from(u32_at(p, at)) << 32 | u64::from(u32_at(p, at + 4))
}

/// The session a local wireless message is about, when it is long enough to say one.
pub fn session_of(body: &[u8]) -> Option<Session> {
    body.get(..16)?.try_into().ok()
}

/// A packet being written.
pub struct Out(pub(crate) Vec<u8>);

impl Out {
    pub fn new(version: u8, kind: u8) -> Self {
        Out(vec![b'S', b'N', version, kind])
    }
    pub fn bytes(mut self, b: &[u8]) -> Self {
        self.0.extend_from_slice(b);
        self
    }
    pub fn u8(self, v: u8) -> Self {
        self.bytes(&[v])
    }
    pub fn u16(self, v: u16) -> Self {
        self.bytes(&v.to_be_bytes())
    }
    pub fn u32(self, v: u32) -> Self {
        self.bytes(&v.to_be_bytes())
    }
    pub fn u64(self, v: u64) -> Self {
        self.bytes(&v.to_be_bytes())
    }
    /// `b` cut or zero-filled to `size` bytes.
    pub fn field(mut self, b: &[u8], size: usize) -> Self {
        let end = self.0.len() + size;
        self.0.extend_from_slice(&b[..b.len().min(size)]);
        self.0.resize(end, 0);
        self
    }
    pub fn done(self) -> Vec<u8> {
        self.0
    }
}

/// A fixed field's text: up to its first zero.
pub fn text(raw: &[u8]) -> String {
    let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

/// A game's mod set (count u8, count x (hash u32, name length u8, name)) cut to its own length; None when it is not one.
pub fn mods_block(raw: &[u8]) -> Option<&[u8]> {
    let count = usize::from(*raw.first()?);
    if count > MODS {
        return None;
    }
    let mut end = 1;
    for _ in 0..count {
        let name = usize::from(*raw.get(end + 4)?);
        end += 5 + name;
        if name > MOD_NAME || end > raw.len() {
            return None;
        }
    }
    Some(&raw[..end])
}

/// What of a mod set parts players: its mods' hashes, whatever their names and order.
pub fn mods_key(block: &[u8]) -> Vec<u32> {
    let (mut hashes, mut at) = (Vec::new(), 1);
    while at < block.len() {
        hashes.push(u32_at(block, at));
        at += 5 + usize::from(block[at + 4]);
    }
    hashes.sort_unstable();
    hashes
}

/// The blocks after a JOIN's mod set: (lobby ticket, online level; 0 when it says none). Reading stops at a block that is
/// not known, or one cut short.
pub fn join_blocks(mut raw: &[u8]) -> (Option<&[u8]>, u16) {
    let (mut ticket, mut level) = (None, 0);
    while raw.len() >= 4 {
        let value = u16_at(raw, 2);
        let rest = &raw[4..];
        raw = match &raw[..2] {
            b"TK" if usize::from(value) <= crate::ticket::MAX && usize::from(value) <= rest.len() => {
                let (t, rest) = rest.split_at(usize::from(value));
                ticket = Some(t);
                rest
            }
            b"CV" => {
                level = value;
                rest
            }
            _ => break,
        };
    }
    (ticket, level)
}

/// The addresses of a network's stations (its host, node 0, left out); None when the NetworkInfo is not one a game makes,
/// or its host is not `owner`.
pub fn stations(info: &[u8], owner: u32) -> Option<Vec<u32>> {
    let (count, most) = (info[INFO_COUNT], info[INFO_MOST]);
    let advert = u16::from_le_bytes([info[INFO_ADVERT_SIZE], info[INFO_ADVERT_SIZE + 1]]);
    if count < 1 || count > most || most > 8 || advert > 0x180 {
        return None;
    }
    let mut nodes = Vec::new();
    for i in 0..8 {
        let node = &info[INFO_NODES + NODE * i..][..NODE];
        if node[0xB] == 0 {
            if i == 0 {
                return None;
            }
            continue;
        }
        let ip = u32::from_le_bytes([node[0], node[1], node[2], node[3]]);
        if ip & 0xFFFF_0000 != SUBNET || (i == 0 && ip != owner) || nodes.contains(&ip) {
            return None;
        }
        nodes.push(ip);
    }
    (nodes.len() == usize::from(count)).then(|| nodes.split_off(1))
}

/// A virtual address as text.
pub fn ip_text(ip: u32) -> std::net::Ipv4Addr {
    ip.into()
}
