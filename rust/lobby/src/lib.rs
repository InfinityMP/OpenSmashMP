// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from OpenSmash-Ultimate's lobby (../../../tools/ssbu_relay.py) by Denkishi, Levi Ladden (SNO2207) and the other
// authors named in this repository's README and history. Changed for OpenSmashMP in December 2026.
//! The lobby every player's game joins to play online, and the relay that carries their matches.
//!
//! A game joins with its lobby ticket and gets an address on a virtual network, 10.13.0.0/16. The rooms players open in
//! Local Wireless are listed to the others, two players looking for an opponent are paired, and a room's traffic goes
//! through here to its own players only. No player ever learns another's address.
//!
//! This is the state alone, with no socket and no clock: [`Lobby::received`] takes a packet and the time it came,
//! [`Lobby::sweep`] is called every second or so, and [`Lobby::take_out`] gives the packets to send. `tools/ssbu_relay.py`
//! is the reference, and describes protocol SN message by message. The game speaks version 2 unless told otherwise;
//! version 3 adds the room browser, matchmaking and rollback messages.
//!
//! Not here, though the reference has it: direct connections between players and all that finds a way through their
//! routers, ssbu-recomp's protocol SU (it has no place for a ticket), and the ban list (bans are the seat server's).

pub mod flood;
mod online;
pub mod ticket;
pub mod wire;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flood::{Flood, Flooding, Mode};
pub use online::{Event, Seat, Together};
use tracing::{debug, info, warn};
use wire::*;

/// Version 13.0.5's main module build id, the only game version let in.
pub const GAME_BUILD: &str = "21450C647B8C5940ED5B68218EA128FD3C5D597D";
/// The public lobby's code: rollback messages there go only to an opponent or a player of the same room.
const PUBLIC: &str = "smash";
/// Rooms in a LIST's answer (the game's Rooms List holds no more), and in the room browser's.
const LIST_MAX: usize = 24;
const ROOMS_MAX: usize = 1000;
/// The shortest time between two PEERS to a player.
const PEERS_GAP: Duration = Duration::from_millis(250);
const RB_MAX: usize = 1500;

const ALREADY_ON: &str = "your account is already playing: close that game first";
const OLD_CLIENT: &str = "this server needs a newer OpenSmash: update the game";
/// (barred: the Identity Provider says this account may not play any more)
const BARRED: &str = "your Infinity account may not play: see Infinity Launcher";
const OTHER_BUILD: &str = "this server needs game version 13.0.5";

#[derive(Debug, Clone)]
pub struct Options {
    /// What lobby tickets are signed with.
    pub secret: Vec<u8>,
    /// The lowest online level (the JOIN's `CV` block) let in.
    pub min_client_level: u16,
    pub max_clients: usize,
    /// Players whose address has not answered yet, at most.
    pub max_pending: usize,
    /// Players at most from one internet address.
    pub per_host: usize,
    /// Answers a second to JOINs of strangers from one internet address, and how many at once.
    pub gate: (f64, f64),
    /// A player's packets and bytes a second.
    pub packet_rate: f64,
    pub byte_rate: f64,
    /// The largest game datagram.
    pub max_data: usize,
    pub client_timeout: Duration,
    pub pending_timeout: Duration,
    /// How long after its last advert a room is listed, and kept.
    pub listed_for: Duration,
    pub room_timeout: Duration,
    /// How long a search lasts, and how long two players matched have to get together.
    pub search_for: Duration,
    pub match_for: Duration,
    /// What is done about a player who floods the server ([`flood`]).
    pub flood: Mode,
}

/// Who makes a call of the server: a signed-in player, or an address before sign-in.
#[derive(Debug, Clone, Copy)]
pub enum Caller<'a> {
    Player { account: &'a str, name: &'a str, from: IpAddr },
    Address(IpAddr),
}

/// What a player kicked for flooding reads (63 bytes at most).
fn flooded(left: Duration) -> String {
    format!("too many calls to the server: try again in {}", flood::shown(left))
}

impl Options {
    pub fn new(secret: Vec<u8>) -> Self {
        Options {
            secret,
            min_client_level: 2,
            max_clients: 2000,
            max_pending: 1000,
            per_host: 8,
            gate: (5.0, 20.0),
            packet_rate: 600.0,
            byte_rate: 400_000.0,
            max_data: 1500,
            client_timeout: Duration::from_secs(10),
            pending_timeout: Duration::from_secs(3),
            listed_for: Duration::from_millis(3500),
            room_timeout: Duration::from_secs(10),
            search_for: Duration::from_secs(120),
            match_for: Duration::from_secs(180),
            flood: Mode::Watch,
        }
    }
}

/// A token bucket: `rate` a second, up to `burst` saved.
#[derive(Debug)]
pub struct Bucket {
    rate: f64,
    burst: f64,
    level: f64,
    at: Instant,
}

impl Bucket {
    pub fn new(rate: f64, burst: f64, now: Instant) -> Self {
        Bucket { rate, burst, level: burst, at: now }
    }
    pub fn take(&mut self, now: Instant, n: f64) -> bool {
        self.level = self.burst.min(self.level + now.saturating_duration_since(self.at).as_secs_f64() * self.rate);
        self.at = now;
        let enough = self.level >= n;
        if enough {
            self.level -= n;
        }
        enough
    }
    pub fn idle_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.at)
    }
}

/// Which players meet: those whose game says all of this alike. Version 2 says no simulation version or mods that count.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Part {
    version: u8,
    build: Vec<u8>,
    sim: u32,
    mods: Vec<u32>,
    code: String,
}

/// The players of one [`Part`].
#[derive(Debug, Default)]
struct Group {
    players: BTreeSet<u32>,
    /// Those searching, the longest waiting first.
    searching: Vec<u32>,
    rooms: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Room,
    Rollback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum State {
    Idle = 0,
    Searching = 1,
    Matched = 2,
    Timeout = 3,
    PeerLeft = 4,
    Together = 5,
    Expired = 6,
}

/// How a player's last search ended, for when its game asks again.
#[derive(Debug, Clone)]
struct Ended {
    state: State,
    role: u8,
    peer: u32,
    name: String,
}

const HOSTS: u8 = 1;
const JOINS: u8 = 2;

#[derive(Debug)]
struct Match {
    host: u32,
    guest: u32,
    at: Instant,
    /// The guest was told that the host's room is open.
    room_said: bool,
    /// Who has sent the other a rollback message.
    talked: HashSet<u32>,
}

impl Match {
    fn other(&self, ip: u32) -> u32 {
        if ip == self.host {
            self.guest
        } else {
            self.host
        }
    }
}

#[derive(Debug)]
struct Client {
    at: SocketAddr,
    nonce: u64,
    /// Proves the address is real, once it came back.
    cookie: u64,
    verified: bool,
    seen: Instant,
    ping: Option<u16>,
    account: String,
    name: String,
    version: u8,
    build: Vec<u8>,
    sim: u32,
    mods: Vec<u8>,
    part: Arc<Part>,
    /// The room it asked to join, and the one it hosts.
    claim: Option<Session>,
    hosts: Option<Session>,
    // What its game says of direct connections. It is only passed on: nobody is introduced here.
    can_direct: bool,
    direct_ok: bool,
    peers_version: u32,
    peers_sent: Vec<u8>,
    peers_at: Option<Instant>,
    // Matchmaking.
    search_id: Option<u32>,
    searching_since: Option<Instant>,
    kind: Kind,
    matched: Option<u64>,
    ended: Option<Ended>,
    /// The player of its last rollback match.
    rb_peer: Option<u32>,
    packets: Bucket,
    bytes: Bucket,
    joins: Bucket,
    lists: Bucket,
    match_asks: Bucket,
}

/// A room a player hosts, from its latest advert.
#[derive(Debug)]
struct Room {
    owner: u32,
    info: Vec<u8>,
    stations: Vec<u32>,
    updated: Instant,
    /// The host's ping in steps of 100 ms when it opened: the list must not reorder under a player's cursor.
    distance: Option<u16>,
    opened: u64,
    /// The players last told who is in it.
    told: BTreeSet<u32>,
}

impl Room {
    fn count(&self) -> u8 {
        self.info[INFO_COUNT]
    }
    fn open(&self) -> bool {
        self.info[INFO_POLICY] != 1 && self.count() < self.info[INFO_MOST]
    }
}

/// Counts for a status page.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub online: usize,
    pub rooms: usize,
    pub open_rooms: usize,
    /// Players in a room with another.
    pub playing: usize,
    pub searching: usize,
}

/// A room or a match as the Infinity portal shows it: its players by gamertag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// "room" (Local Wireless), "quickplay" (a rollback match) or, from the Online mode, "arena".
    pub kind: &'static str,
    /// "waiting" (it takes players) or "playing".
    pub state: &'static str,
    pub capacity: u32,
    pub players: Vec<String>,
}

/// A player of the lobby in no room or match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Idle {
    pub account: String,
    pub name: String,
    pub searching: bool,
}

/// What [`Lobby::seen`] gives.
#[derive(Debug, Default)]
pub struct Seen {
    pub lobbies: Vec<Shown>,
    pub idle: Vec<Idle>,
    /// Every player's gamertag, by account.
    pub names: HashMap<String, String>,
}

pub struct Lobby {
    o: Options,
    clients: HashMap<u32, Client>,
    by_addr: HashMap<SocketAddr, u32>,
    by_account: HashMap<String, u32>,
    groups: HashMap<Arc<Part>, Group>,
    /// Players of a lobby code, whatever their game's mods: (version, code) -> how many.
    codes: HashMap<(u8, String), usize>,
    rooms: HashMap<Session, Room>,
    matches: HashMap<u64, Match>,
    /// Players whose address answered, by internet address.
    per_host: HashMap<IpAddr, usize>,
    pending: usize,
    gates: HashMap<IpAddr, Bucket>,
    next_ip: u32,
    next_id: u64,
    dirty_rooms: BTreeSet<Session>,
    dirty_clients: BTreeSet<u32>,
    out: Vec<(SocketAddr, Vec<u8>)>,
    events: Vec<Event>,
    together: Option<Together>,
    /// Accounts that may not play, until (unix seconds): the tickets they still hold are refused until then.
    barred: HashMap<String, u64>,
    /// Players who left since the last call: their account, and the internet address they played from.
    departed: Vec<(String, IpAddr)>,
    /// Quickplay matches whose two games got together since the last call: (account, gamertag), host first.
    fought: Vec<[(String, String); 2]>,
    flood: Flood,
}

fn count16(n: usize) -> u16 {
    n.min(0xFFFF) as u16
}

/// A local wireless message as a player's game would send it.
fn ldn_packet(version: u8, src: u32, dst: u32, kind: u8, body: &[u8]) -> Vec<u8> {
    let head = Out::new(version, DATA).u32(src).u32(dst).u16(LDN_PORT).u16(LDN_PORT);
    head.bytes(&[b'L', kind, 0, 0]).bytes(body).done()
}

impl Lobby {
    pub fn new(o: Options) -> Self {
        Lobby {
            o,
            clients: HashMap::new(),
            by_addr: HashMap::new(),
            by_account: HashMap::new(),
            groups: HashMap::new(),
            codes: HashMap::new(),
            rooms: HashMap::new(),
            matches: HashMap::new(),
            per_host: HashMap::new(),
            pending: 0,
            gates: HashMap::new(),
            next_ip: SUBNET + 2,
            next_id: 0,
            dirty_rooms: BTreeSet::new(),
            dirty_clients: BTreeSet::new(),
            out: Vec::new(),
            events: Vec::new(),
            together: None,
            barred: HashMap::new(),
            departed: Vec::new(),
            fought: Vec::new(),
            flood: Flood::default(),
        }
    }

    /// The Quickplay matches whose two games got together (both talk, through the relay or in the host's room) since
    /// the last call: (account, gamertag) of each, host first. A pairing that fell through is never among them.
    pub fn take_fought(&mut self) -> Vec<[(String, String); 2]> {
        std::mem::take(&mut self.fought)
    }

    /// The packets to send since the last call.
    pub fn take_out(&mut self) -> Vec<(SocketAddr, Vec<u8>)> {
        std::mem::take(&mut self.out)
    }

    /// The players who left since the last call: account, and the internet address they played from.
    pub fn take_departed(&mut self) -> Vec<(String, IpAddr)> {
        std::mem::take(&mut self.departed)
    }

    /// The gamertag of `account`, if it is in the lobby.
    pub fn name_of(&self, account: &str) -> Option<String> {
        let c = self.by_account.get(account).and_then(|ip| self.clients.get(ip))?;
        c.verified.then(|| c.name.clone())
    }

    /// The accounts of the players in the lobby.
    pub fn accounts(&self) -> Vec<String> {
        self.clients.values().filter(|c| c.verified).map(|c| c.account.clone()).collect()
    }

    /// `account` may not play until `until` (unix seconds; past every ticket it may hold): out now if it is in. Whether
    /// it was.
    pub fn bar(&mut self, account: &str, until: u64) -> bool {
        self.barred.insert(account.to_string(), until);
        self.put_out(account, "barred", BARRED)
    }

    /// `account` may play again (it was given a new sign-in). A timeout for flooding stays.
    pub fn unbar(&mut self, account: &str) {
        self.barred.remove(account);
    }

    /// One call of the server by `who` ([`flood`]): the lobby's own requests, and from beside it HTTP and sign-in.
    /// Err: refused, with what the caller reads. A call from this machine (the HTTPS front, a health check) is not
    /// counted.
    pub fn call(&mut self, who: Caller<'_>, method: &'static str, now: Instant) -> Result<(), String> {
        let (key, account, name, from) = match who {
            _ if self.o.flood == Mode::Off => return Ok(()),
            Caller::Player { account, name, from } => (format!("account {account}"), Some(account), name, from),
            Caller::Address(ip) if ip.is_loopback() => return Ok(()),
            Caller::Address(ip) => (format!("ip {ip}"), None, "-", ip),
        };
        let enforce = self.o.flood == Mode::Enforce;
        if let Some(left) = self.flood.timed_out(&key, now).filter(|_| enforce) {
            return Err(flooded(left));
        }
        let player = account.unwrap_or("-");
        let shown = |e: &flood::Episode| (format!("{:.0}", e.secs), format!("{:.1}", e.per_sec()));
        match self.flood.call(&key, method, now) {
            Flooding::No => Ok(()),
            Flooding::Over if enforce => Err("too many calls to the server: slow down".into()),
            Flooding::Over => Ok(()),
            Flooding::Sustained(e) if !enforce => {
                let ((secs, per_sec), top) = (shown(&e), e.shown_top());
                warn!(player, gamertag = name, address = %from, secs, calls = e.calls, per_sec, top, "flooding (watch only): would kick");
                Ok(())
            }
            Flooding::Sustained(e) => {
                let (strike, timeout) = self.flood.kick(&key, now);
                let ((secs, per_sec), top, mins) = (shown(&e), e.shown_top(), timeout.as_secs() / 60);
                warn!(player, gamertag = name, address = %from, strike, timeout_mins = mins, secs, calls = e.calls, per_sec, top, "flooding: kicked");
                let why = flooded(timeout);
                if let Some(account) = account {
                    self.put_out(account, "kicked for flooding", &why);
                }
                Err(why)
            }
            Flooding::Ended(e) => {
                let ((secs, per_sec), top) = (shown(&e), e.shown_top());
                info!(player, gamertag = name, address = %from, secs, calls = e.calls, per_sec, top, "flooding ended");
                Ok(())
            }
        }
    }

    /// Puts `account` out of the lobby, if it is in, telling its game why: its rooms close, and its streams of the
    /// Online mode end (the [`Event::Left`] it leaves).
    fn put_out(&mut self, account: &str, log: &str, why: &str) -> bool {
        let Some(ip) = self.by_account.get(account).copied() else { return false };
        let (version, at, nonce) = {
            let c = &self.clients[&ip];
            (c.version, c.at, c.nonce)
        };
        self.drop_client(ip, log);
        self.reject(version, at, nonce, TICKET, why);
        true
    }

    /// The lobby request a player's datagram is, if it is one that is counted: only one that proves it comes from the
    /// player (its nonce and cookie), and none of the game traffic the relay carries.
    fn counted(&self, ip: u32, version: u8, kind: u8, p: &[u8]) -> Option<&'static str> {
        let c = self.clients.get(&ip).filter(|c| c.verified && c.version == version)?;
        let (nonce, cookie) = (p.len() >= 12 && u64_at(p, 4) == c.nonce, p.len() >= 12 && u64_at(p, 4) == c.cookie);
        match kind {
            JOIN if nonce => Some("join"),
            PING if nonce && p.len() >= PING_SIZE && u64_at(p, 20) == c.cookie => Some("ping"),
            LEAVE if nonce => Some("leave"),
            LIST if cookie => Some("list"),
            ROOMS if cookie => Some("rooms"),
            MATCH if cookie => Some("match"),
            _ => None,
        }
    }

    pub fn status(&self) -> Status {
        Status {
            online: self.clients.len() - self.pending,
            rooms: self.rooms.len(),
            open_rooms: self.rooms.values().filter(|r| r.open()).count(),
            playing: self.rooms.keys().map(|s| self.members(s).len()).filter(|n| *n > 1).sum(),
            searching: self.groups.values().map(|g| g.searching.len()).sum(),
        }
    }

    /// What the lobby shows the Infinity portal: its rooms and rollback matches, and who is in it, by gamertag. No
    /// room id, code or address is in it.
    pub fn seen(&self) -> Seen {
        let name = |ip: &u32| self.clients.get(ip).map(|c| c.name.clone());
        let mut seen = Seen::default();
        for (session, room) in &self.rooms {
            let players: Vec<String> = self.members(session).iter().filter_map(name).collect();
            let state = if room.open() { "waiting" } else { "playing" };
            seen.lobbies.push(Shown { kind: "room", state, capacity: room.info[INFO_MOST].into(), players });
        }
        for m in self.matches.values() {
            let players: Vec<String> = [m.host, m.guest].iter().filter_map(name).collect();
            seen.lobbies.push(Shown { kind: "quickplay", state: "playing", capacity: 2, players });
        }
        let busy: HashSet<u32> =
            self.rooms.keys().flat_map(|s| self.members(s)).chain(self.matches.values().flat_map(|m| [m.host, m.guest])).collect();
        let searching: HashSet<u32> = self.groups.values().flat_map(|g| g.searching.iter().copied()).collect();
        for (ip, c) in self.clients.iter().filter(|(_, c)| c.verified) {
            seen.names.insert(c.account.clone(), c.name.clone());
            if !busy.contains(ip) {
                seen.idle.push(Idle { account: c.account.clone(), name: c.name.clone(), searching: searching.contains(ip) });
            }
        }
        seen.idle.sort_by(|a, b| a.name.cmp(&b.name));
        seen
    }

    // ---- plumbing ------------------------------------------------------------------------------
    fn to(&mut self, ip: u32, packet: Vec<u8>) {
        if let Some(c) = self.clients.get(&ip) {
            self.out.push((c.at, packet));
        }
    }

    fn reject(&mut self, version: u8, at: SocketAddr, nonce: u64, reason: u8, why: &str) {
        debug!(%at, reason, why, "refused");
        // (the text ends with a zero: 63 bytes of it at most)
        let p = Out::new(version, REJECT).u64(nonce).u8(reason).field(&why.as_bytes()[..why.len().min(63)], 64);
        self.out.push((at, p.done()));
    }

    /// Whether a stranger at this address may be answered now: a lobby must not answer floods from made-up addresses.
    fn gate(&mut self, at: SocketAddr, now: Instant) -> bool {
        let (rate, burst) = self.o.gate;
        self.gates.entry(at.ip()).or_insert_with(|| Bucket::new(rate, burst, now)).take(now, 1.0)
    }

    /// A free virtual address, handed out in turn: one just freed is not used again at once.
    fn new_ip(&mut self) -> Option<u32> {
        for _ in 0..0x1_0000 {
            let ip = self.next_ip;
            self.next_ip = if ip >= SUBNET + 0xFFFE { SUBNET + 2 } else { ip + 1 };
            if !matches!(ip & 0xFF, 0 | 255) && ip != NAT_CHECK_SECOND && !self.clients.contains_key(&ip) {
                return Some(ip);
            }
        }
        None
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn part(&self, ip: u32) -> &Arc<Part> {
        &self.clients[&ip].part
    }

    /// Whether `b` is a player `a` can meet, other than itself.
    fn meets(&self, a: u32, b: u32) -> bool {
        a != b && self.clients.get(&b).is_some_and(|c| c.verified && c.part == *self.part(a))
    }

    // ---- who is in which room ------------------------------------------------------------------
    /// A room's players: its host, and every station it lists that asked to join it.
    fn members(&self, session: &Session) -> Vec<u32> {
        let Some(room) = self.rooms.get(session) else { return Vec::new() };
        let joined = room.stations.iter().copied();
        let joined = joined.filter(|ip| self.clients.get(ip).is_some_and(|c| c.claim.as_ref() == Some(session)));
        std::iter::once(room.owner).chain(joined).collect()
    }

    fn room_of(&self, ip: u32) -> Option<Session> {
        let c = self.clients.get(&ip)?;
        c.hosts.or_else(|| c.claim.filter(|s| self.rooms.get(s).is_some_and(|r| r.stations.contains(&ip))))
    }

    /// `ip`'s room, if any, needs its players told who is in it.
    fn mark(&mut self, ip: u32) {
        self.dirty_rooms.extend(self.room_of(ip));
        self.dirty_clients.insert(ip);
    }

    /// A room is gone: its players are told, with the host's own LM_GONE if there is one.
    fn close(&mut self, session: Session, packet: Option<Vec<u8>>) {
        let members = self.members(&session);
        let Some(room) = self.rooms.remove(&session) else { return };
        let owner = room.owner;
        let version = self.clients[&owner].version;
        let packet = packet.unwrap_or_else(|| ldn_packet(version, owner, BROADCASTS[0], LM_GONE, &session));
        self.dirty_rooms.remove(&session);
        self.dirty_clients.extend(members.iter().chain(&room.told));
        for m in members.into_iter().filter(|m| *m != owner) {
            self.to(m, packet.clone());
            self.clients.get_mut(&m).expect("a member").claim = None;
        }
        let part = self.part(owner).clone();
        self.groups.get_mut(&part).expect("its players' group").rooms -= 1;
        self.clients.get_mut(&owner).expect("the host").hosts = None;
        debug!(host = %ip_text(owner), "room closed");
    }

    fn drop_client(&mut self, ip: u32, why: &str) {
        if let Some(m) = self.clients[&ip].matched {
            self.leave_match(ip, m);
        }
        self.unsearch(ip);
        if let Some(session) = self.clients[&ip].hosts {
            self.close(session, None);
        }
        // (its room's host is told at once, not after the host's own timeout)
        if let Some(session) = self.room_of(ip) {
            let owner = self.rooms[&session].owner;
            let packet = ldn_packet(self.clients[&owner].version, ip, owner, LM_LEAVE, &session);
            self.to(owner, packet);
            self.dirty_rooms.insert(session);
        }
        self.dirty_clients.remove(&ip);
        let c = self.clients.remove(&ip).expect("a player");
        self.by_addr.remove(&c.at);
        self.by_account.remove(&c.account);
        let group = self.groups.get_mut(&c.part).expect("its group");
        group.players.remove(&ip);
        if group.players.is_empty() {
            self.groups.remove(&c.part);
        }
        let code = (c.version, c.part.code.clone());
        let players = self.codes.get_mut(&code).expect("its lobby code");
        *players -= 1;
        if *players == 0 {
            self.codes.remove(&code);
        }
        if c.verified {
            self.host_less(c.at.ip());
            self.departed.push((c.account.clone(), c.at.ip()));
        } else {
            self.pending -= 1;
        }
        self.events.push(Event::Left(ip));
        info!(player = c.name, ip = %ip_text(ip), why, "left");
    }

    fn host_less(&mut self, host: IpAddr) {
        if let Some(n) = self.per_host.get_mut(&host) {
            *n -= 1;
            if *n == 0 {
                self.per_host.remove(&host);
            }
        }
    }

    /// Its cookie came back: the address is real.
    fn verify(&mut self, ip: u32, now: Instant) {
        let c = self.clients.get_mut(&ip).expect("a player");
        c.seen = now;
        if !c.verified {
            c.verified = true;
            self.pending -= 1;
            *self.per_host.entry(c.at.ip()).or_default() += 1;
        }
    }

    // ---- packets -------------------------------------------------------------------------------
    pub fn received(&mut self, p: &[u8], at: SocketAddr, now: Instant) {
        if p.len() < 4 || &p[..2] != b"SN" {
            return;
        }
        let (version, kind) = (p[2], p[3]);
        if version != V2 && version != V3 {
            if kind == JOIN && p.len() >= OLD_JOIN_SIZE && self.gate(at, now) {
                let why = format!("different netplay version (lobby 2 or 3, you {version})");
                self.reject(version, at, u64_at(p, 4), OTHER_VERSION, &why);
            }
            return;
        }
        let known = self.by_addr.get(&at).copied();
        if let Some((ip, method)) = known.and_then(|ip| Some((ip, self.counted(ip, version, kind, p)?))) {
            let c = &self.clients[&ip];
            let (account, name) = (c.account.clone(), c.name.clone());
            let who = Caller::Player { account: &account, name: &name, from: at.ip() };
            if self.call(who, method, now).is_err() {
                // (refused, but it is there: it must not time out for that; or kicked, and told)
                if let Some(c) = self.clients.get_mut(&ip) {
                    c.seen = now;
                }
                return self.flush(now);
            }
        }
        if kind == JOIN {
            self.on_join(version, p, at, now);
        } else if let Some(ip) = self.by_addr.get(&at).copied().filter(|ip| self.clients[ip].version == version) {
            self.player_packet(ip, kind, p, now);
        }
        self.flush(now);
    }

    fn player_packet(&mut self, ip: u32, kind: u8, p: &[u8], now: Instant) {
        let c = self.clients.get_mut(&ip).expect("a player");
        let (version, nonce, cookie) = (c.version, c.nonce, c.cookie);
        let proved = p.len() >= 12 && u64_at(p, 4) == cookie;
        match kind {
            PING if p.len() >= PING_SIZE && u64_at(p, 4) == nonce && u64_at(p, 20) == cookie => self.on_ping(ip, p, now),
            LEAVE if p.len() >= 12 && u64_at(p, 4) == nonce => self.drop_client(ip, "left"),
            DATA => self.on_data(ip, p, now),
            LIST if proved && p.len() >= 16 => {
                self.verify(ip, now);
                if self.clients.get_mut(&ip).expect("a player").lists.take(now, 1.0) {
                    self.on_list(ip, p, now);
                }
            }
            ROOMS if version == V3 && proved => {
                self.verify(ip, now);
                if p.len() >= 16 && self.clients.get_mut(&ip).expect("a player").lists.take(now, 1.0) {
                    self.on_rooms(ip, u32_at(p, 12), now);
                }
            }
            MATCH if version == V3 && proved => {
                self.verify(ip, now);
                if p.len() >= 17 && self.clients.get_mut(&ip).expect("a player").match_asks.take(now, 1.0) {
                    self.on_match(ip, p[12], u32_at(p, 13), now);
                }
            }
            RB if version == V3 && proved => {
                self.verify(ip, now);
                self.on_rb(ip, p, now);
            }
            _ => {}
        }
    }

    /// JOIN: nonce, lobby code, name, build, then the simulation version and mod set (version 2: after 'W' 'S'), then the
    /// ticket and online level.
    fn on_join(&mut self, version: u8, p: &[u8], at: SocketAddr, now: Instant) {
        if p.len() < JOIN_SIZE + if version == V3 { 5 } else { 0 } {
            return;
        }
        let nonce = u64_at(p, 4);
        let code = text(&p[12..12 + NAME]);
        let mut build = p[12 + 2 * NAME..JOIN_SIZE].to_ascii_uppercase();
        while build.last() == Some(&0) {
            build.pop();
        }
        let says = version == V3 || p[JOIN_SIZE..].starts_with(b"WS");
        let at_sim = JOIN_SIZE + if version == V3 { 0 } else { 2 };
        let tail = p.get(at_sim + 4..).filter(|_| says).unwrap_or_default();
        let mods = mods_block(tail);
        if version == V3 && mods.is_none() {
            if self.gate(at, now) {
                self.reject(version, at, nonce, BAD_MODS, "the lobby cannot read your game's mod list");
            }
            return;
        }
        let (ticket, level) = mods.map_or((None, 0), |m| join_blocks(&tail[m.len()..]));
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        // (the ticket first: the older a game, the less it can say of one)
        let player = match ticket::check(&self.o.secret, ticket, unix) {
            Ok(p) if self.barred.get(&p.account).is_some_and(|until| *until > unix) => Err((TICKET, BARRED)),
            Ok(_) if level < self.o.min_client_level => Err((LEVEL, OLD_CLIENT)),
            Ok(player) => Ok(player),
            Err(why) => Err((TICKET, why)),
        };
        let player = match player {
            Ok(player) => player,
            Err((reason, why)) => {
                if self.gate(at, now) {
                    self.reject(version, at, nonce, reason, why);
                }
                return;
            }
        };
        let timed_out = self.flood.timed_out(&format!("account {}", player.account), now);
        if let Some(left) = timed_out.filter(|_| self.o.flood == Mode::Enforce) {
            if self.gate(at, now) {
                self.reject(version, at, nonce, TICKET, &flooded(left));
            }
            return;
        }
        let (sim, mods) = match mods {
            Some(m) => (u32_at(p, at_sim), m.to_vec()),
            None => (0, vec![0]),
        };
        let part = Part {
            version,
            build: build.clone(),
            sim: if version == V3 { sim } else { 0 },
            mods: if version == V3 { mods_key(&mods) } else { Vec::new() },
            code,
        };
        let Some(ip) = self.place(at, nonce, player, part, now) else { return };
        let c = self.clients.get_mut(&ip).expect("a player");
        (c.seen, c.build, c.sim, c.mods) = (now, build, sim, mods);
        let flags = IS_LOBBY | if version == V3 { HAS_ROOMS | HAS_MATCH | HAS_RB } else { 0 };
        let welcome = Out::new(version, WELCOME).u64(nonce).u32(ip).u64(c.cookie).u8(flags).u8(0).done();
        self.to(ip, welcome);
    }

    /// The player a JOIN comes from: the same again, one back from a new port, or a new one; None when turned away.
    fn place(&mut self, at: SocketAddr, nonce: u64, player: ticket::Player, part: Part, now: Instant) -> Option<u32> {
        let same = |c: &Client| c.nonce == nonce && c.account == player.account && *c.part == part;
        if let Some(ip) = self.by_addr.get(&at).copied() {
            if same(&self.clients[&ip]) {
                return Some(ip);
            }
            self.drop_client(ip, "restarted");
        }
        let on = self.by_account.get(&player.account).copied();
        if let Some(ip) = on.filter(|ip| self.clients[ip].verified && same(&self.clients[ip])) {
            let c = self.clients.get_mut(&ip).expect("a player"); // (its router gave it another port)
            let was = std::mem::replace(&mut c.at, at);
            self.by_addr.remove(&was);
            self.by_addr.insert(at, ip);
            self.host_less(was.ip());
            *self.per_host.entry(at.ip()).or_default() += 1;
            return Some(ip);
        }
        if !self.gate(at, now) {
            return None;
        }
        let version = part.version;
        let refused = if part.build != GAME_BUILD.as_bytes() {
            Some((OTHER_GAME, OTHER_BUILD.to_string()))
        } else if self.clients.len() >= self.o.max_clients || self.pending >= self.o.max_pending {
            Some((FULL, "the lobby is full".into()))
        } else if self.per_host.get(&at.ip()).is_some_and(|n| *n >= self.o.per_host) {
            Some((FULL, format!("too many players from your address ({})", self.o.per_host)))
        } else if on.is_some() {
            // (the one that is on stays: two games that took each other's place would both keep coming back. One that
            // crashed is gone after the timeout, and the game asks again by itself)
            Some((TICKET, ALREADY_ON.into()))
        } else {
            None
        };
        if let Some((reason, why)) = refused {
            self.reject(version, at, nonce, reason, &why);
            return None;
        }
        let Some(ip) = self.new_ip() else {
            self.reject(version, at, nonce, FULL, "the lobby is full");
            return None;
        };
        info!(player = player.name, ip = %ip_text(ip), code = part.code, version, "joined");
        let part = self.groups.get_key_value(&part).map_or_else(|| Arc::new(part), |(known, _)| known.clone());
        self.groups.entry(part.clone()).or_default().players.insert(ip);
        *self.codes.entry((version, part.code.clone())).or_default() += 1;
        self.by_addr.insert(at, ip);
        self.by_account.insert(player.account.clone(), ip);
        self.pending += 1;
        let client = Client {
            at,
            nonce,
            cookie: rand::random(),
            verified: false,
            seen: now,
            ping: None,
            account: player.account,
            name: player.name,
            version,
            build: Vec::new(),
            sim: 0,
            mods: vec![0],
            part,
            claim: None,
            hosts: None,
            can_direct: false,
            direct_ok: false,
            peers_version: 0,
            peers_sent: Vec::new(),
            peers_at: None,
            search_id: None,
            searching_since: None,
            kind: Kind::Room,
            matched: None,
            ended: None,
            rb_peer: None,
            packets: Bucket::new(self.o.packet_rate, self.o.packet_rate * 2.0, now),
            bytes: Bucket::new(self.o.byte_rate, self.o.byte_rate * 2.0, now),
            joins: Bucket::new(2.0, 8.0, now),
            lists: Bucket::new(4.0, 8.0, now),
            match_asks: Bucket::new(2.0, 8.0, now),
        };
        self.clients.insert(ip, client);
        Some(ip)
    }

    fn on_ping(&mut self, ip: u32, p: &[u8], now: Instant) {
        self.verify(ip, now);
        let c = self.clients.get_mut(&ip).expect("a player");
        c.ping = Some(u16_at(p, 28)).filter(|ms| *ms != 0xFFFF);
        if p.len() >= PING_EXT_SIZE {
            let (have, direct_ok) = (u32_at(p, 30), p[40] & 1 != 0);
            let (changed, lost) = (!c.can_direct || c.direct_ok != direct_ok, have != c.peers_version);
            (c.can_direct, c.direct_ok) = (true, direct_ok);
            if changed {
                self.mark(ip);
            }
            if lost {
                self.sync(ip, now, true);
            }
        }
        let c = &self.clients[&ip];
        let group = &self.groups[&c.part];
        let mut pong = Out::new(c.version, PONG).bytes(&p[12..20]);
        pong = pong.u16(count16(group.players.len())).u16(count16(group.rooms)).u8(1);
        if c.version == V3 {
            let of_code = self.codes[&(V3, c.part.code.clone())];
            pong = pong.u16(count16(group.searching.len())).u16(count16(of_code));
        }
        self.to(ip, pong.done());
    }

    /// Whether a player's datagram may be carried: from a real address, not too big, within its rates.
    fn admit(&mut self, ip: u32, size: usize, copies: usize, now: Instant) -> bool {
        let c = self.clients.get_mut(&ip).expect("a player");
        c.packets.take(now, copies as f64) && c.bytes.take(now, (size * copies) as f64)
    }

    fn on_data(&mut self, ip: u32, p: &[u8], now: Instant) {
        let c = self.clients.get_mut(&ip).expect("a player");
        if p.len() < 16 || !c.verified {
            return;
        }
        c.seen = now;
        if p.len() - 16 > self.o.max_data || !self.admit(ip, p.len(), 1, now) || u32_at(p, 4) != ip {
            return;
        }
        let (dst, sport, dport) = (u32_at(p, 8), u16_at(p, 12), u16_at(p, 14));
        if sport != LDN_PORT && dport != LDN_PORT {
            self.on_game(ip, p, dst);
        } else if sport == dport && p.len() >= 20 && p[16] == b'L' {
            self.on_ldn(ip, p, dst, now);
        }
    }

    /// The game's own traffic: only within a room or a match of the game server's, between its players; and to the server.
    fn on_game(&mut self, ip: u32, p: &[u8], dst: u32) {
        if online::is_server(dst) {
            return self.on_server(ip, dst, u16_at(p, 12), u16_at(p, 14), &p[16..]);
        }
        if !BROADCASTS.contains(&dst) && self.together(ip, dst) {
            return self.to(dst, p.to_vec());
        }
        let Some(session) = self.room_of(ip) else { return };
        for m in self.members(&session) {
            if m != ip && (m == dst || BROADCASTS.contains(&dst)) {
                self.to(m, p.to_vec());
            }
        }
    }

    // ---- rooms ---------------------------------------------------------------------------------
    /// Local wireless's own messages: only those its protocol has, between the players they concern.
    fn on_ldn(&mut self, ip: u32, p: &[u8], dst: u32, now: Instant) {
        let (kind, body) = (p[17], &p[20..]);
        if BROADCASTS.contains(&dst) {
            if kind == LM_ADVERTISE {
                self.on_advertise(ip, p, now);
            } else if kind == LM_GONE {
                if let Some(session) = self.clients[&ip].hosts.filter(|s| session_of(body) == Some(*s)) {
                    self.close(session, Some(p.to_vec()));
                }
            }
            return;
        }
        if !self.meets(ip, dst) {
            return;
        }
        let (mine, theirs) = (&self.clients[&ip], &self.clients[&dst]);
        let said = session_of(body);
        let allowed = match kind {
            LM_JOIN => said.is_some() && theirs.hosts == said,
            // The host answering one who asked.
            LM_ACCEPT | LM_REJECT | LM_KICK => mine.hosts.is_some() && theirs.claim == mine.hosts,
            // A station to its host.
            LM_KEEP | LM_LEAVE => said.is_some() && mine.claim == said && theirs.hosts == said,
            _ => false,
        };
        if !allowed {
            return;
        }
        if kind == LM_JOIN {
            if !self.clients.get_mut(&ip).expect("a player").joins.take(now, 1.0) {
                return;
            }
            if let Some(own) = self.clients[&ip].hosts {
                self.close(own, None); // (a host cannot be joining: its room is gone)
            }
            self.mark(ip);
            self.clients.get_mut(&ip).expect("a player").claim = said;
            self.dirty_rooms.extend(said);
        }
        self.to(dst, p.to_vec());
        if kind == LM_LEAVE {
            self.clients.get_mut(&ip).expect("a player").claim = None;
            self.dirty_rooms.extend(said);
            self.dirty_clients.insert(ip);
        }
    }

    fn on_advertise(&mut self, ip: u32, p: &[u8], now: Instant) {
        let Some(info) = p.get(20..20 + INFO) else { return };
        let Some(stations) = stations(info, ip) else { return };
        let session = session_of(&info[INFO_SESSION..]).expect("16 bytes");
        match self.rooms.get(&session) {
            Some(room) if room.owner != ip => return,
            Some(_) => {}
            None => {
                // A new room: one at a time, so it replaces the host's last.
                if let Some(last) = self.clients[&ip].hosts {
                    self.close(last, None);
                }
                self.mark(ip); // (it was perhaps a station of another)
                let opened = self.new_id();
                let room = Room {
                    owner: ip,
                    info: Vec::new(),
                    stations: Vec::new(),
                    updated: now,
                    distance: None,
                    opened,
                    told: BTreeSet::new(),
                };
                self.rooms.insert(session, room);
                let c = self.clients.get_mut(&ip).expect("a player");
                (c.claim, c.hosts) = (None, Some(session));
                let part = c.part.clone();
                self.groups.get_mut(&part).expect("its group").rooms += 1;
                debug!(host = %ip_text(ip), "room opened");
            }
        }
        let before = self.members(&session);
        let ping = self.clients[&ip].ping;
        let room = self.rooms.get_mut(&session).expect("just made");
        room.distance = room.distance.or(ping.map(|ms| ms.min(1000) / 100));
        if room.stations != stations {
            self.dirty_rooms.insert(session);
        }
        (room.info, room.stations, room.updated) = (info.to_vec(), stations, now);
        // (to whoever is in it, and whoever just left it, so that they learn it at once)
        let told: BTreeSet<u32> = before.into_iter().chain(self.members(&session)).filter(|m| *m != ip).collect();
        for m in told {
            self.to(m, p.to_vec());
        }
        let c = &self.clients[&ip];
        if let Some(id) = c.matched.filter(|id| c.kind == Kind::Room && self.matches[id].host == ip) {
            self.match_room(id, session, now);
        }
    }

    fn listed(&self, room: &Room, now: Instant) -> bool {
        now.saturating_duration_since(room.updated) <= self.o.listed_for
    }

    /// The rooms of a player's lobby code, its own key's first; then the open ones, the fuller ones, those whose host is
    /// closer, the older ones.
    fn rooms_for(&self, ip: u32, every_key: bool, now: Instant) -> Vec<&Room> {
        let part = self.part(ip);
        let mut rooms: Vec<(bool, &Room)> = Vec::new();
        for room in self.rooms.values().filter(|r| self.listed(r, now)) {
            let theirs = self.part(room.owner);
            if theirs == part || (every_key && theirs.version == part.version && theirs.code == part.code) {
                rooms.push((theirs != part, room));
            }
        }
        rooms.sort_by_key(|(other, r)| (*other, !r.open(), u8::MAX - r.count(), r.distance.unwrap_or(10), r.opened));
        rooms.into_iter().map(|(_, r)| r).collect()
    }

    /// The game's Rooms List. Version 3's flags: 1 every key's rooms, each with its host's build, simulation version and
    /// mods; 2 a host its player picked, to come first; 4 a page of the others.
    fn on_list(&mut self, ip: u32, p: &[u8], now: Instant) {
        let c = &self.clients[&ip];
        let flags = if c.version == V3 { p.get(16).copied().unwrap_or(0) } else { 0 };
        let picked = if flags & 2 != 0 && p.len() >= 21 { Some(u32_at(p, 17)) } else { None };
        let page = if flags & 4 != 0 && p.len() >= 23 { usize::from(u16_at(p, 21)) } else { 0 };
        let host = c.matched.map(|id| self.matches[&id].host).filter(|h| *h != ip);
        let rooms = self.rooms_for(ip, flags & 1 != 0, now).into_iter().filter(|r| r.owner != ip);
        let (mut first, rest): (Vec<&Room>, Vec<&Room>) =
            rooms.partition(|r| Some(r.owner) == host || Some(r.owner) == picked);
        first.sort_by_key(|r| Some(r.owner) != host);
        let start = if page * LIST_MAX < rest.len() { page * LIST_MAX } else { 0 };
        let mut answers = Vec::new();
        for room in first.into_iter().chain(rest.into_iter().skip(start)).take(LIST_MAX) {
            let mut listing = Out::new(c.version, LISTING).bytes(&p[12..16]).u32(room.owner).bytes(&room.info);
            if flags & 1 != 0 {
                let h = &self.clients[&room.owner];
                listing = listing.field(&h.build, BUILD).u32(h.sim).bytes(&h.mods);
            }
            answers.push(listing.done());
        }
        answers.push(Out::new(c.version, LIST_END).bytes(&p[12..16]).u8(answers.len() as u8).done());
        for a in answers {
            self.to(ip, a);
        }
    }

    /// The room browser: flags 1 open, 2 the asker's own, 4 its mods are known, 8 of the asker's key: one it can join.
    fn on_rooms(&mut self, ip: u32, seq: u32, now: Instant) {
        let mut answers = Vec::new();
        for room in self.rooms_for(ip, true, now).into_iter().take(ROOMS_MAX) {
            let h = &self.clients[&room.owner];
            let flags =
                u8::from(room.open()) | u8::from(room.owner == ip) << 1 | 4 | u8::from(h.part == *self.part(ip)) << 3;
            let info = Out::new(V3, ROOM_INFO).u32(seq).u32(room.owner).u8(room.count()).u8(room.info[INFO_MOST]).u8(flags);
            answers.push(info.field(h.name.as_bytes(), NAME).field(&h.build, BUILD).u32(h.sim).bytes(&h.mods).done());
        }
        let n = answers.len();
        answers.push(Out::new(V3, ROOMS_END).u32(seq).u8(n.min(255) as u8).u16(n as u16).done());
        for a in answers {
            self.to(ip, a);
        }
    }

    // ---- matchmaking ---------------------------------------------------------------------------
    /// MATCH: op 1 searches for a room, 2 for a rollback match (asked again every 2 s); 0 cancels.
    fn on_match(&mut self, ip: u32, op: u8, id: u32, now: Instant) {
        let c = &self.clients[&ip];
        let kind = match op {
            0 => {
                if let Some(m) = c.matched {
                    self.leave_match(ip, m);
                }
                self.unsearch(ip);
                let c = self.clients.get_mut(&ip).expect("a player");
                c.search_id = Some(id);
                c.ended = Some(Ended { state: State::Idle, role: 0, peer: 0, name: String::new() });
                return self.match_send(ip, now);
            }
            1 => Kind::Room,
            2 => Kind::Rollback,
            _ => return,
        };
        if c.search_id == Some(id) && (c.matched.is_some() || c.searching_since.is_some() || c.ended.is_some()) {
            return self.match_send(ip, now); // (the same search: how it stands, or how it ended)
        }
        if let Some(m) = c.matched {
            self.leave_match(ip, m); // (a new search: that match is over)
        }
        self.unsearch(ip);
        let c = self.clients.get_mut(&ip).expect("a player");
        (c.search_id, c.ended, c.kind) = (Some(id), None, kind);
        let part = c.part.clone();
        let waiting = self.groups[&part].searching.iter().copied().find(|x| self.clients[x].kind == kind);
        let Some(other) = waiting else {
            self.clients.get_mut(&ip).expect("a player").searching_since = Some(now);
            self.groups.get_mut(&part).expect("its group").searching.push(ip);
            return self.match_send(ip, now);
        };
        self.unsearch(other);
        // The one with an open room hosts, else the one that waited longer.
        let has_room = |x: u32| kind == Kind::Room && self.clients[&x].hosts.is_some_and(|s| self.rooms[&s].open());
        let (host, guest) = if has_room(ip) && !has_room(other) { (ip, other) } else { (other, ip) };
        let m = self.new_id();
        self.matches.insert(m, Match { host, guest, at: now, room_said: false, talked: HashSet::new() });
        for (x, peer) in [(host, guest), (guest, host)] {
            let c = self.clients.get_mut(&x).expect("a player");
            c.matched = Some(m);
            if kind == Kind::Rollback {
                c.rb_peer = Some(peer);
            }
        }
        debug!(host = %ip_text(host), guest = %ip_text(guest), ?kind, "matched");
        self.match_send(host, now);
        self.match_send(guest, now);
        if let Some(session) = self.clients[&host].hosts.filter(|_| kind == Kind::Room) {
            self.match_room(m, session, now);
        }
    }

    /// A rollback message to a player of its key, or (destination 0, on a private code) to all of them. Once one went
    /// each way between the two of a rollback match, they are together.
    fn on_rb(&mut self, ip: u32, p: &[u8], now: Instant) {
        if p.len() <= 16 || p.len() > RB_MAX {
            return;
        }
        let dst = u32_at(p, 12);
        // (two in one match of the game server's are partners as well)
        if self.clients[&ip].rb_peer != Some(dst) && self.together(ip, dst) {
            self.clients.get_mut(&ip).expect("a player").rb_peer = Some(dst);
        }
        if self.part(ip).code == PUBLIC {
            let partner = self.clients[&ip].rb_peer == Some(dst);
            if !partner && !self.room_of(ip).is_some_and(|s| self.members(&s).contains(&dst)) {
                return;
            }
        }
        let to: Vec<u32> = match dst {
            0 => self.groups[self.part(ip)].players.iter().copied().filter(|x| self.meets(ip, *x)).collect(),
            _ => Some(dst).filter(|x| self.meets(ip, *x)).into_iter().collect(),
        };
        if to.is_empty() || !self.admit(ip, p.len(), to.len(), now) {
            return;
        }
        let message = Out::new(V3, RB).u32(ip).bytes(&p[16..]).done();
        for x in to {
            self.to(x, message.clone());
        }
        let c = &self.clients[&ip];
        if let Some(id) = c.matched.filter(|_| c.kind == Kind::Rollback) {
            let m = self.matches.get_mut(&id).expect("its match");
            if m.other(ip) == dst {
                m.talked.insert(ip);
                if m.talked.len() == 2 {
                    self.match_over(id, State::Together, now);
                }
            }
        }
    }

    fn unsearch(&mut self, ip: u32) {
        let c = self.clients.get_mut(&ip).expect("a player");
        if c.searching_since.take().is_some() {
            let part = c.part.clone();
            self.groups.get_mut(&part).expect("its group").searching.retain(|x| *x != ip);
        }
    }

    /// A match's host advertised its room: with the guest in it they are together; once it is open, both are told.
    fn match_room(&mut self, id: u64, session: Session, now: Instant) {
        let m = &self.matches[&id];
        let (host, guest) = (m.host, m.guest);
        if self.members(&session).contains(&guest) {
            self.match_over(id, State::Together, now);
        } else if self.rooms[&session].open() && !m.room_said {
            self.matches.get_mut(&id).expect("its match").room_said = true;
            self.match_send(guest, now);
            self.match_send(host, now);
        }
    }

    /// `ip` gives up its match: only the other player is told.
    fn leave_match(&mut self, ip: u32, id: u64) {
        let m = self.matches.remove(&id).expect("its match");
        let other = m.other(ip);
        self.clients.get_mut(&ip).expect("a player").matched = None;
        self.search_over(other, &m, State::PeerLeft);
        self.match_send(other, m.at); // (no seconds waited: it is over)
    }

    fn match_over(&mut self, id: u64, state: State, now: Instant) {
        let m = self.matches.remove(&id).expect("a match");
        if state == State::Together && self.fought.len() < 256 {
            let who = |ip: u32| (self.clients[&ip].account.clone(), self.clients[&ip].name.clone());
            let pair = [who(m.host), who(m.guest)];
            self.fought.push(pair);
        }
        for ip in [m.host, m.guest] {
            self.search_over(ip, &m, state);
        }
        for ip in [m.host, m.guest] {
            self.match_send(ip, now);
        }
    }

    fn search_over(&mut self, ip: u32, m: &Match, state: State) {
        let (peer, role) = (m.other(ip), if m.host == ip { HOSTS } else { JOINS });
        let name = self.clients[&peer].name.clone();
        let c = self.clients.get_mut(&ip).expect("a player");
        c.matched = None;
        c.ended = Some(Ended { state, role, peer, name });
    }

    /// MATCH_STATE: the search's id, how it stands, the player's role, whether the host's room is open, the other player,
    /// how many of its key search and are there, and the seconds waited.
    fn match_send(&mut self, ip: u32, now: Instant) {
        let c = &self.clients[&ip];
        let (mut role, mut open, mut peer, mut name, mut since) = (0, false, 0, "", c.searching_since);
        let state = if let Some(id) = c.matched {
            let m = &self.matches[&id];
            (role, peer, since) = (if m.host == ip { HOSTS } else { JOINS }, m.other(ip), Some(m.at));
            name = &self.clients[&peer].name;
            let room = self.clients[&m.host].hosts.map(|s| &self.rooms[&s]);
            open = room.is_some_and(|r| r.open() && self.listed(r, now));
            State::Matched
        } else if since.is_some() {
            State::Searching
        } else if let Some(e) = &c.ended {
            (role, peer, name) = (e.role, e.peer, &e.name);
            e.state
        } else {
            State::Idle
        };
        let group = &self.groups[&c.part];
        let waited = since.map_or(0, |t| now.saturating_duration_since(t).as_secs().min(0xFFFF) as u16);
        let p = Out::new(c.version, MATCH_STATE).u32(c.search_id.unwrap_or(0)).u8(state as u8).u8(role).u8(u8::from(open));
        let p =
            p.u32(peer).field(name.as_bytes(), NAME).u16(count16(group.searching.len())).u16(count16(group.players.len()));
        self.to(ip, p.u16(waited).done());
    }

    // ---- who is in the room, told to its players -------------------------------------------------
    fn flush(&mut self, now: Instant) {
        for session in std::mem::take(&mut self.dirty_rooms) {
            let members: BTreeSet<u32> = self.members(&session).into_iter().collect();
            if let Some(room) = self.rooms.get_mut(&session) {
                let before = std::mem::replace(&mut room.told, members.clone());
                self.dirty_clients.extend(members.into_iter().chain(before));
            }
        }
        for ip in std::mem::take(&mut self.dirty_clients) {
            self.sync(ip, now, false);
        }
    }

    /// Sends `ip` the players of its room, when they changed (or `again`, when it lost the last). None is introduced:
    /// addresses and secret are zero. Flags: 2 its player turned direct connections off, 4 its game has none.
    fn sync(&mut self, ip: u32, now: Instant, again: bool) {
        let Some(c) = self.clients.get(&ip).filter(|c| c.can_direct) else { return };
        let mut peers = self.room_of(ip).map_or_else(Vec::new, |s| self.members(&s));
        peers.retain(|m| *m != ip);
        peers.sort_unstable();
        let mut entries = Vec::new();
        for m in &peers {
            let m_c = &self.clients[m];
            let flags = if m_c.direct_ok {
                0
            } else if m_c.can_direct {
                2
            } else {
                4
            };
            entries.extend_from_slice(&m.to_be_bytes());
            let name = &m_c.name.as_bytes()[..m_c.name.len().min(NAME)];
            entries.extend_from_slice(name);
            entries.resize(entries.len() + NAME - name.len(), 0);
            entries.push(flags);
            entries.resize(entries.len() + 4 + 2 + 4 + 2 + 8, 0);
        }
        let changed = entries != c.peers_sent;
        if !changed && !again {
            return;
        }
        if c.peers_at.is_some_and(|t| now.saturating_duration_since(t) < PEERS_GAP) {
            self.dirty_clients.insert(ip); // (later: a room changing fast sends no flood)
            return;
        }
        let c = self.clients.get_mut(&ip).expect("a player");
        if changed {
            c.peers_version = c.peers_version.wrapping_add(1).max(1);
            c.peers_sent = entries;
        }
        c.peers_at = Some(now);
        let p = Out::new(c.version, PEERS).u64(c.cookie).u32(c.peers_version).u8(peers.len() as u8).bytes(&c.peers_sent);
        self.to(ip, p.done());
    }

    // ---- housekeeping ----------------------------------------------------------------------------
    /// Players, rooms, searches and matches whose time is up.
    pub fn sweep(&mut self, now: Instant) {
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.barred.retain(|_, until| *until > unix);
        let since = |t: Instant| now.saturating_duration_since(t);
        let (known, pending) = (self.o.client_timeout, self.o.pending_timeout);
        let gone = self.clients.iter().filter(|(_, c)| since(c.seen) > if c.verified { known } else { pending });
        for ip in gone.map(|(ip, _)| *ip).collect::<Vec<_>>() {
            self.drop_client(ip, "timed out");
        }
        let stale = self.rooms.iter().filter(|(_, r)| since(r.updated) > self.o.room_timeout);
        for session in stale.map(|(s, _)| *s).collect::<Vec<_>>() {
            self.close(session, None);
        }
        let tired = self.clients.iter().filter(|(_, c)| c.searching_since.is_some_and(|t| since(t) > self.o.search_for));
        for ip in tired.map(|(ip, _)| *ip).collect::<Vec<_>>() {
            self.unsearch(ip);
            let c = self.clients.get_mut(&ip).expect("a player");
            c.ended = Some(Ended { state: State::Timeout, role: 0, peer: 0, name: String::new() });
            self.match_send(ip, now);
        }
        let expired = self.matches.iter().filter(|(_, m)| since(m.at) > self.o.match_for);
        for id in expired.map(|(id, _)| *id).collect::<Vec<_>>() {
            self.match_over(id, State::Expired, now);
        }
        self.gates.retain(|_, b| b.idle_for(now) <= Duration::from_secs(60));
        self.flood.sweep(now);
        self.flush(now);
    }
}

#[cfg(test)]
mod tests;
