// SPDX-License-Identifier: GPL-3.0-or-later
// After the reference's tests: ../../../tests/test_ssbu_relay.py, test_ssbu_relay_v3.py and test_ssbu_relay_tickets.py.
//! Made-up games against the lobby, on a clock of the test's own.

use super::*;

const SECRET: &[u8] = b"a test secret, of these tests only";
const BCAST: u32 = BROADCASTS[0];
const GAME_PORT: u16 = 12345;
const SIM: u32 = 7;

fn unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn mods(entries: &[(&str, u32)]) -> Vec<u8> {
    let mut out = vec![entries.len() as u8];
    for (name, hash) in entries {
        out.extend(hash.to_be_bytes());
        out.push(name.len() as u8);
        out.extend(name.as_bytes());
    }
    out
}

#[derive(Clone)]
struct Game {
    at: SocketAddr,
    nonce: u64,
    version: u8,
    code: &'static str,
    build: String,
    sim: u32,
    mods: Vec<u8>,
    ticket: Option<String>,
    level: Option<u16>,
    /// Says in its PINGs that it can connect directly.
    ext: bool,
    have: u32,
    ip: u32,
    cookie: u64,
}

impl Game {
    fn packet(&self, kind: u8) -> Out {
        Out::new(self.version, kind)
    }
    fn join(&self) -> Vec<u8> {
        let p = self.packet(JOIN).u64(self.nonce).field(self.code.as_bytes(), NAME).field(b"Not the ticket's", NAME);
        let p = p.field(self.build.as_bytes(), BUILD);
        let p = if self.version == V2 { p.bytes(b"WS") } else { p };
        let mut p = p.u32(self.sim).bytes(&self.mods);
        if let Some(t) = &self.ticket {
            p = p.bytes(b"TK").u16(t.len() as u16).bytes(t.as_bytes());
        }
        if let Some(level) = self.level {
            p = p.bytes(b"CV").u16(level);
        }
        p.done()
    }
}

struct Net {
    lobby: Lobby,
    now: Instant,
    inbox: HashMap<SocketAddr, Vec<Vec<u8>>>,
    made: u16,
}

impl Net {
    fn new() -> Self {
        let mut o = Options::new(SECRET.to_vec());
        (o.per_host, o.gate) = (1000, (1000.0, 1000.0)); // (every game here is at one address)
        Net { lobby: Lobby::new(o), now: Instant::now(), inbox: HashMap::new(), made: 0 }
    }

    /// A game nobody has seen yet, signed in as an account of its own.
    fn game(&mut self) -> Game {
        self.made += 1;
        Game {
            at: SocketAddr::from(([127, 0, 0, 1], 1000 + self.made)),
            nonce: 5000 + u64::from(self.made),
            version: V3,
            code: "v3test",
            build: GAME_BUILD.into(),
            sim: SIM,
            mods: mods(&[]),
            ticket: Some(ticket::sign(SECRET, &format!("id{0}|P{0}|{1}", self.made, unix() + 600))),
            level: Some(2),
            ext: false,
            have: 0,
            ip: 0,
            cookie: 0,
        }
    }

    fn player(&mut self) -> Game {
        self.player_with(|_| {})
    }

    fn player_with(&mut self, change: impl FnOnce(&mut Game)) -> Game {
        let mut g = self.game();
        change(&mut g);
        self.enter(&mut g);
        g
    }

    fn enter(&mut self, g: &mut Game) {
        self.welcome(g);
        self.ping(g).expect("a PONG");
    }

    fn welcome(&mut self, g: &mut Game) {
        self.send(g, g.join());
        let w = self.first(g, WELCOME).expect("a WELCOME");
        assert_eq!((w.len(), u64_at(&w, 4), w[25]), (26, g.nonce, 0));
        (g.ip, g.cookie) = (u32_at(&w, 12), u64_at(&w, 16));
    }

    fn collect(&mut self) {
        for (at, p) in self.lobby.take_out() {
            self.inbox.entry(at).or_default().push(p);
        }
    }

    fn send(&mut self, g: &Game, p: Vec<u8>) {
        self.lobby.received(&p, g.at, self.now);
        self.collect();
    }

    /// Time passes, a sweep every half second; `alive` games ping.
    fn pass(&mut self, seconds: f64, alive: &[&Game]) {
        for _ in 0..(seconds * 2.0).round() as u32 {
            self.now += Duration::from_millis(500);
            for g in alive {
                self.ping(g);
            }
            self.lobby.sweep(self.now);
            self.collect();
        }
    }

    /// The packets of `kind` that came for `g`, in its version; they leave the inbox.
    fn all(&mut self, g: &Game, kind: u8) -> Vec<Vec<u8>> {
        let inbox = self.inbox.entry(g.at).or_default();
        let (got, rest) = std::mem::take(inbox).into_iter().partition(|p| p[3] == kind);
        *inbox = rest;
        let got: Vec<Vec<u8>> = got;
        assert!(got.iter().all(|p| p[..3] == [b'S', b'N', g.version]));
        got
    }

    fn first(&mut self, g: &Game, kind: u8) -> Option<Vec<u8>> {
        self.all(g, kind).into_iter().next()
    }

    fn refused(&mut self, g: &Game, reason: u8, why: &str) {
        let before = self.lobby.clients.len();
        self.send(g, g.join());
        let r = self.first(g, REJECT).expect("a REJECT");
        assert_eq!((r.len(), u64_at(&r, 4), r[12], text(&r[13..])), (77, g.nonce, reason, why.to_string()));
        assert!(self.first(g, WELCOME).is_none());
        assert_eq!(self.lobby.clients.len(), before);
    }

    fn ping_ms(&mut self, g: &Game, ms: u16) -> Option<Vec<u8>> {
        let mut p = g.packet(PING).u64(g.nonce).u64(1234).u64(g.cookie).u16(ms);
        if g.ext {
            p = p.u32(g.have).u32(0x0A00_0001).u16(40000).u8(1).u8(0);
        }
        self.send(g, p.done());
        self.first(g, PONG)
    }

    fn ping(&mut self, g: &Game) -> Option<Vec<u8>> {
        self.ping_ms(g, 20)
    }

    fn leave(&mut self, g: &Game) {
        self.send(g, g.packet(LEAVE).u64(g.nonce).done());
    }

    fn data_as(&mut self, g: &Game, src: u32, dst: u32, ports: (u16, u16), payload: &[u8]) {
        self.send(g, g.packet(DATA).u32(src).u32(dst).u16(ports.0).u16(ports.1).bytes(payload).done());
    }

    fn data(&mut self, g: &Game, dst: u32, payload: &[u8]) {
        self.data_as(g, g.ip, dst, (GAME_PORT, GAME_PORT), payload);
    }

    fn ldn(&mut self, g: &Game, dst: u32, kind: u8, body: &[u8]) {
        self.data_as(g, g.ip, dst, (LDN_PORT, LDN_PORT), &[&[b'L', kind, 0, 0], body].concat());
    }

    fn advertise(&mut self, g: &Game, session: &Session, stations: &[u32]) {
        self.ldn(g, BCAST, LM_ADVERTISE, &info_of(session, g.ip, stations, 8));
    }

    /// The game payloads that came: (source, payload).
    fn datas(&mut self, g: &Game) -> Vec<(u32, Vec<u8>)> {
        self.all(g, DATA).into_iter().map(|p| (u32_at(&p, 4), p[16..].to_vec())).collect()
    }

    /// The kinds of local wireless messages that came.
    fn ldns(&mut self, g: &Game) -> Vec<u8> {
        self.datas(g).into_iter().map(|(_, p)| p[1]).collect()
    }

    /// `host`'s room, with `guests` in it.
    fn room(&mut self, host: &Game, guests: &[&Game]) -> Session {
        let session: Session = rand::random();
        self.advertise(host, &session, &[]);
        let mut inside = Vec::new();
        for g in guests {
            self.ldn(g, host.ip, LM_JOIN, &session);
            inside.push(g.ip);
            self.advertise(host, &session, &inside);
        }
        assert_eq!(self.ldns(host), vec![LM_JOIN; guests.len()]);
        self.inbox.clear();
        session
    }

    /// The hosts in a LIST's answer.
    fn list(&mut self, g: &Game, tail: &[u8]) -> Vec<u32> {
        self.now += Duration::from_millis(250); // (its rate)
        self.send(g, g.packet(LIST).u64(g.cookie).u32(7).bytes(tail).done());
        let rooms = self.all(g, LISTING);
        let end = self.first(g, LIST_END).expect("a LIST_END");
        assert_eq!((u32_at(&end, 4), usize::from(end[8])), (7, rooms.len()));
        rooms.iter().map(|p| u32_at(p, 8)).collect()
    }

    fn ask(&mut self, g: &Game, op: u8, id: u32) {
        self.send(g, g.packet(MATCH).u64(g.cookie).u8(op).u32(id).done());
    }

    /// The last MATCH_STATE that came: (id, state, role, room open, the other player, its name).
    fn state(&mut self, g: &Game) -> Option<(u32, u8, u8, u8, u32, String)> {
        let p = self.all(g, MATCH_STATE).pop()?;
        assert_eq!(p.len(), 53);
        Some((u32_at(&p, 4), p[8], p[9], p[10], u32_at(&p, 11), text(&p[15..47])))
    }

    fn rb(&mut self, g: &Game, dst: u32, message: &[u8]) {
        self.send(g, g.packet(RB).u64(g.cookie).u32(dst).bytes(message).done());
    }

    fn rbs(&mut self, g: &Game) -> Vec<(u32, Vec<u8>)> {
        self.all(g, RB).into_iter().map(|p| (u32_at(&p, 4), p[8..].to_vec())).collect()
    }

    /// The players in the newest PEERS: (address, name, flags). Every address and secret in it must be zero.
    fn peers(&mut self, g: &mut Game) -> Option<Vec<(u32, String, u8)>> {
        let p = self.all(g, PEERS).pop()?;
        assert_eq!(u64_at(&p, 4), g.cookie);
        g.have = u32_at(&p, 12);
        assert_eq!(p.len(), 17 + usize::from(p[16]) * 57);
        let entry = |e: &[u8]| {
            assert!(e[37..].iter().all(|b| *b == 0), "an address or secret was told");
            (u32_at(e, 0), text(&e[4..36]), e[36])
        };
        Some(p[17..].chunks(57).map(entry).collect())
    }
}

fn info_of(session: &Session, owner: u32, stations: &[u32], most: u8) -> Vec<u8> {
    let mut info = vec![0; INFO];
    info[INFO_SESSION..INFO_SESSION + 16].copy_from_slice(session);
    info[INFO_MOST] = most;
    info[INFO_COUNT] = 1 + stations.len() as u8;
    for (i, ip) in std::iter::once(&owner).chain(stations).enumerate() {
        let node = &mut info[INFO_NODES + NODE * i..];
        node[..4].copy_from_slice(&ip.to_le_bytes());
        (node[0xA], node[0xB]) = (i as u8, 1);
    }
    info
}

// ---- joining -------------------------------------------------------------------------------------

#[test]
fn welcome_and_pong() {
    let mut net = Net::new();
    for (version, flags, pong) in [(V2, 1, 17), (V3, 1 | 4 | 8 | 16, 21)] {
        let mut g = net.game();
        g.version = version;
        net.send(&g, g.join());
        let w = net.first(&g, WELCOME).unwrap();
        assert_eq!(w[24], flags);
        (g.ip, g.cookie) = (u32_at(&w, 12), u64_at(&w, 16));
        assert_eq!((g.ip & 0xFFFF_0000, net.lobby.status().online), (SUBNET, usize::from(version - V2)));
        let p = net.ping(&g).unwrap();
        assert_eq!((p.len(), u64_at(&p, 4), u16_at(&p, 12), u16_at(&p, 14), p[16]), (pong, 1234, 1, 0, 1));
        let c = &net.lobby.clients[&g.ip];
        assert_eq!((c.verified, c.name.as_str()), (true, if version == V2 { "P1" } else { "P2" }));
    }
}

#[test]
fn other_versions_told() {
    let mut net = Net::new();
    let mut g = net.game();
    for version in [1, 4] {
        g.version = version;
        net.refused(&g, OTHER_VERSION, &format!("different netplay version (lobby 2 or 3, you {version})"));
    }
    let short = g.join()[..OLD_JOIN_SIZE - 1].to_vec();
    net.send(&g, short);
    assert!(net.first(&g, REJECT).is_none());
}

#[test]
fn other_builds_refused() {
    let mut net = Net::new();
    for version in [V2, V3] {
        let mut g = net.game();
        g.version = version;
        for build in ["4A3F8ED7DCCE3AD4541A3A2F7622B5B57FC8A55C", "", "21450C64"] {
            g.build = build.into();
            net.refused(&g, OTHER_GAME, OTHER_BUILD);
        }
        g.build = GAME_BUILD.to_lowercase();
        net.enter(&mut g);
    }
}

#[test]
fn bad_mod_sets_refused() {
    let mut net = Net::new();
    let mut too_many = vec![33];
    too_many.resize(1 + 33 * 5, 0);
    for bad in [too_many, mods(&[(&"x".repeat(32), 1)])] {
        let mut g = net.game();
        (g.mods, g.ticket, g.level) = (bad, None, None);
        net.refused(&g, BAD_MODS, "the lobby cannot read your game's mod list");
    }
    let g = net.game();
    for cut in [JOIN_SIZE, JOIN_SIZE + 4] {
        net.send(&g, g.join()[..cut].to_vec());
    }
    assert!(net.inbox.values().all(Vec::is_empty));
}

#[test]
fn tickets() {
    let mut net = Net::new();
    for version in [V2, V3] {
        let mut g = net.game();
        (g.version, g.mods) = (version, mods(&[("a mod", 5), ("another", 9)]));
        let good = g.ticket.take();
        net.refused(&g, TICKET, ticket::NONE);
        g.ticket = Some(ticket::sign(SECRET, &format!("a|b|{}", unix() - 5)));
        net.refused(&g, TICKET, ticket::OLD);
        g.ticket = Some(ticket::sign(b"somebody else's secret", &format!("a|b|{}", unix() + 60)));
        net.refused(&g, TICKET, ticket::BAD);
        g.ticket = good;
        for level in [None, Some(1)] {
            g.level = level;
            net.refused(&g, LEVEL, OLD_CLIENT);
        }
        g.level = Some(3);
        net.enter(&mut g);
    }
    // (the game's region check: version 2 with nothing after the build)
    let g = net.game();
    let bare = g.packet(JOIN).bytes(&g.join()[4..JOIN_SIZE]).done();
    net.send(&Game { version: V2, ..g.clone() }, [b"SN\x02", &bare[3..]].concat());
    assert_eq!(net.first(&Game { version: V2, ..g }, REJECT).unwrap()[12], TICKET);
}

#[test]
fn one_game_an_account() {
    let mut net = Net::new();
    let first = net.player();
    let mut second = net.game();
    second.ticket = first.ticket.clone();
    net.refused(&second, TICKET, ALREADY_ON);
    second.version = V2;
    net.refused(&second, TICKET, ALREADY_ON);
    net.leave(&first);
    assert!(net.lobby.by_account.is_empty() && net.lobby.groups.is_empty() && net.lobby.codes.is_empty());
    net.enter(&mut second);
}

#[test]
fn restarts_and_new_ports() {
    let mut net = Net::new();
    let mut g = net.player();
    let ip = g.ip;
    net.welcome(&mut g);
    assert_eq!(g.ip, ip); // (its JOIN again)
    g.nonce += 1000; // (a new game from the same address and port takes its own place)
    net.enter(&mut g);
    assert_eq!(net.lobby.clients.len(), 1);
    let (ip, old) = (g.ip, g.at);
    g.at.set_port(9999);
    net.enter(&mut g); // (its router gave it another port)
    assert_eq!((g.ip, net.lobby.clients.len(), net.lobby.by_addr.contains_key(&old)), (ip, 1, false));
    assert_eq!(net.lobby.per_host.values().copied().collect::<Vec<_>>(), [1]);
    let mut thief = net.game();
    thief.nonce = g.nonce; // (even knowing the session's number)
    net.enter(&mut thief);
    assert_ne!(thief.ip, g.ip);
    assert_eq!(net.lobby.clients[&g.ip].at, g.at);
}

#[test]
fn nothing_before_verified() {
    let mut net = Net::new();
    let mut a = net.game();
    net.welcome(&mut a);
    let real = a.cookie;
    a.cookie ^= 1;
    assert!(net.ping(&a).is_none());
    net.send(&a, a.packet(LIST).u64(a.cookie).u32(1).done());
    net.send(&a, a.packet(ROOMS).u64(a.cookie).u32(1).done());
    net.rb(&a, 0, b"rollback");
    net.advertise(&a, &[1; 16], &[]);
    assert!(net.lobby.rooms.is_empty() && net.inbox.values().all(Vec::is_empty));
    assert_eq!(net.lobby.status().online, 0);
    net.pass(3.5, &[]);
    assert_eq!((net.lobby.clients.len(), net.lobby.pending), (0, 0)); // (it never answered)
    net.welcome(&mut a);
    assert_ne!(a.cookie, real);
    net.list(&a, b"");
    assert_eq!(net.lobby.status().online, 1); // (its cookie came back)
}

#[test]
fn limits() {
    let mut net = Net::new();
    net.lobby.o.per_host = 2;
    let (_a, _b) = (net.player(), net.player());
    let c = net.game();
    net.refused(&c, FULL, "too many players from your address (2)");
    net.lobby.o.max_clients = 2;
    net.refused(&c, FULL, "the lobby is full");

    let mut net = Net::new();
    net.lobby.o.gate = (5.0, 20.0);
    let mut g = net.game();
    g.ticket = None;
    for _ in 0..100 {
        net.send(&g, g.join()); // (a flood is answered a little only)
    }
    assert_eq!(net.all(&g, REJECT).len(), 20);
}

#[test]
fn addresses_are_the_servers_to_give() {
    let mut net = Net::new();
    net.lobby.next_ip = SUBNET + 0xFFFC;
    let ips: Vec<u32> = (0..3).map(|_| net.player().ip & 0xFFFF).collect();
    assert_eq!(ips, [0xFFFC, 0xFFFD, 2]); // (not the NAT check's, nor one that ends in 0 or 255)
}

// ---- who meets -----------------------------------------------------------------------------------

#[test]
fn keys() {
    let mut net = Net::new();
    let alpha = mods(&[("Alpha", 1), ("Beta", 2)]);
    let host = net.player_with(|g| g.mods = alpha.clone());
    let session = net.room(&host, &[]);
    for same in [mods(&[("Beta", 2), ("Alpha", 1)]), mods(&[("alpha", 1), ("Beta (2)", 2)])] {
        let p = net.player_with(|g| g.mods = same);
        assert_eq!(net.list(&p, b""), [host.ip]);
    }
    let apart: [fn(&mut Game); 5] = [
        |g| g.sim += 1,
        |g| g.mods = mods(&[]),
        |g| g.mods = mods(&[("Alpha", 1), ("Beta", 3)]),
        |g| g.code = "other",
        |g| g.version = V2,
    ];
    for change in apart {
        let p = net.player_with(|g| {
            g.mods = alpha.clone();
            change(g);
        });
        assert!(net.list(&p, b"").is_empty());
        net.ldn(&p, host.ip, LM_JOIN, &session);
        net.data(&p, host.ip, b"hello");
    }
    assert!(net.datas(&host).is_empty());
}

/// Version 2 is what the game speaks by default: there its mods do not part players.
#[test]
fn version_2_meets_whatever_the_mods() {
    let mut net = Net::new();
    let host = net.player_with(|g| g.version = V2);
    net.room(&host, &[]);
    let p = net.player_with(|g| (g.version, g.mods, g.sim) = (V2, mods(&[("Alpha", 1)]), SIM + 1));
    assert_eq!(net.list(&p, b""), [host.ip]);
}

// ---- rooms ---------------------------------------------------------------------------------------

#[test]
fn listing_order_and_cap() {
    let mut net = Net::new();
    let mut hosts = Vec::new();
    for fake in [0, 2, 1] {
        let h = net.player();
        let stations: Vec<u32> = (1..=fake).map(|k| h.ip + 0x100 * k).collect(); // (not real players)
        net.advertise(&h, &rand::random(), &stations);
        hosts.push(h.ip);
    }
    let full = net.player();
    net.ldn(&full, BCAST, LM_ADVERTISE, &info_of(&[9; 16], full.ip, &[], 1));
    let far = net.player();
    net.ping_ms(&far, 180);
    net.advertise(&far, &rand::random(), &[]);
    net.ping_ms(&far, 3); // (pings change; the order does not)
    let looker = net.player();
    assert_eq!(net.list(&looker, b""), [hosts[1], hosts[2], hosts[0], far.ip, full.ip]);

    for _ in 0..25 {
        let h = net.player();
        net.advertise(&h, &rand::random(), &[]);
    }
    let first = net.list(&looker, b"");
    let page = |n: u16| [&[4, 0, 0, 0, 0][..], &n.to_be_bytes()].concat();
    let second = net.list(&looker, &page(1));
    assert_eq!((first.len(), second.len()), (LIST_MAX, 6));
    assert!(second.iter().all(|h| !first.contains(h)));
    assert_eq!(net.list(&looker, &page(5)), first); // (past the last page: the first)
    let picked = second[5];
    let top = net.list(&looker, &[&[2][..], &picked.to_be_bytes()].concat());
    assert_eq!((top[0], top.len(), top.iter().filter(|h| **h == picked).count()), (picked, LIST_MAX, 1));
}

#[test]
fn adverts() {
    let mut net = Net::new();
    let (h, looker) = (net.player(), net.player());
    let mut none_active = info_of(&[1; 16], h.ip, &[], 8);
    none_active[INFO_NODES + 0xB] = 0;
    let bad = [
        info_of(&[1; 16], h.ip + 1, &[], 8),
        info_of(&[1; 16], h.ip, &[], 9),
        info_of(&[1; 16], h.ip, &[h.ip], 8),
        info_of(&[1; 16], h.ip, &[0x0808_0808], 8),
        info_of(&[1; 16], h.ip, &[], 8)[..100].to_vec(),
        none_active,
    ];
    for info in bad {
        net.ldn(&h, BCAST, LM_ADVERTISE, &info);
    }
    assert!(net.lobby.rooms.is_empty());
    let first = net.room(&h, &[]);
    assert!(net.list(&h, b"").is_empty()); // (not its own)
    net.advertise(&looker, &first, &[]); // (a session cannot be taken)
    assert_eq!(net.list(&looker, b""), [h.ip]);
    let second = net.room(&h, &[]); // (one room a host)
    assert_eq!(net.lobby.rooms.keys().collect::<Vec<_>>(), [&second]);
    net.ldn(&h, BCAST, LM_GONE, &first); // (not its room now)
    assert_eq!(net.lobby.rooms.len(), 1);
    net.ldn(&h, BCAST, LM_GONE, &second);
    assert!(net.lobby.rooms.is_empty());
    assert_eq!(net.lobby.groups.values().map(|g| g.rooms).sum::<usize>(), 0);
}

#[test]
fn join_handshake() {
    let mut net = Net::new();
    let (host, guest) = (net.player(), net.player());
    let session = net.room(&host, &[]);
    net.ldn(&guest, host.ip, LM_JOIN, &session);
    assert_eq!(net.ldns(&host), [LM_JOIN]);
    net.data(&host, BCAST, b"game"); // (the guest is not in the advert yet)
    net.data(&host, guest.ip, b"game");
    assert!(net.datas(&guest).is_empty());
    net.ldn(&host, guest.ip, LM_ACCEPT, &info_of(&session, host.ip, &[guest.ip], 8));
    net.advertise(&host, &session, &[guest.ip]);
    assert_eq!(net.ldns(&guest), [LM_ACCEPT, LM_ADVERTISE]);
}

#[test]
fn game_traffic_stays_in_the_room() {
    let mut net = Net::new();
    let (host, a, b) = (net.player(), net.player(), net.player());
    let (other, c, stranger) = (net.player(), net.player(), net.player());
    net.room(&host, &[&a, &b]);
    net.room(&other, &[&c]);
    for to in BROADCASTS {
        net.data(&a, to, b"all");
    }
    net.data(&a, b.ip, b"to b");
    net.data(&a, c.ip, b"to c");
    net.data(&stranger, host.ip, b"hi");
    net.data(&stranger, BCAST, b"hi");
    net.data_as(&stranger, a.ip, host.ip, (GAME_PORT, GAME_PORT), b"as if from a");
    net.data(&a, b.ip, &[0; 1501]);
    let all = (a.ip, b"all".to_vec());
    assert_eq!(net.datas(&host), [all.clone(), all.clone()]);
    assert_eq!(net.datas(&b), [all.clone(), all, (a.ip, b"to b".to_vec())]);
    for g in [&a, &c, &other, &stranger] {
        assert!(net.datas(g).is_empty());
    }
}

#[test]
fn forged_messages_dropped() {
    let mut net = Net::new();
    let (host, a, evil) = (net.player(), net.player(), net.player());
    let session = net.room(&host, &[&a]);
    net.ldn(&evil, BCAST, LM_GONE, &session);
    net.ldn(&evil, a.ip, LM_GONE, &session);
    net.ldn(&evil, a.ip, LM_ADVERTISE, &info_of(&session, evil.ip, &[], 8));
    net.ldn(&evil, a.ip, LM_ACCEPT, &info_of(&session, host.ip, &[], 8));
    net.ldn(&evil, a.ip, LM_KICK, &session);
    net.ldn(&evil, host.ip, LM_KEEP, &session);
    net.ldn(&evil, host.ip, LM_LEAVE, &session[..5]);
    net.data_as(&evil, evil.ip, a.ip, (GAME_PORT, LDN_PORT), &[b"L\x07\0\0", &session[..]].concat());
    net.data_as(&evil, evil.ip, a.ip, (LDN_PORT, LDN_PORT), b"L\x07");
    assert!(net.datas(&a).is_empty() && net.datas(&host).is_empty());
    assert_eq!(net.lobby.members(&session), [host.ip, a.ip]);
}

#[test]
fn leaving_and_kicked() {
    let mut net = Net::new();
    let (host, a, b) = (net.player(), net.player(), net.player());
    let session = net.room(&host, &[&a, &b]);
    net.ldn(&a, host.ip, LM_LEAVE, &session);
    assert_eq!(net.ldns(&host), [LM_LEAVE]);
    net.data(&a, BCAST, b"still here?");
    assert!(net.datas(&b).is_empty());
    net.ldn(&host, b.ip, LM_KICK, &session);
    net.advertise(&host, &session, &[]);
    assert_eq!(net.ldns(&b), [LM_KICK, LM_ADVERTISE]); // (who was just put out hears of it)
    assert_eq!(net.lobby.members(&session), [host.ip]);
}

#[test]
fn timeouts_tell_the_others() {
    let mut net = Net::new();
    let (host, a, looker) = (net.player(), net.player(), net.player());
    let session = net.room(&host, &[&a]);
    net.pass(4.0, &[&host, &a, &looker]);
    assert!(net.list(&looker, b"").is_empty()); // (not advertised for a while: not listed, but still there)
    assert!(net.lobby.rooms.contains_key(&session));
    net.advertise(&host, &session, &[a.ip]);
    net.inbox.clear();
    net.pass(10.5, &[&a, &looker]);
    let gone = net.datas(&a);
    assert_eq!((gone.len(), gone[0].0, gone[0].1[1], &gone[0].1[4..]), (1, host.ip, LM_GONE, &session[..]));
    assert_eq!(net.lobby.status(), Status { online: 2, ..Status::default() });

    let (host, a) = (looker, a);
    net.room(&host, &[&a]);
    for _ in 0..21 {
        net.pass(0.5, &[&host]);
        net.lobby.rooms.values_mut().for_each(|r| r.updated = net.now);
    }
    assert_eq!(net.datas(&host).iter().map(|(from, p)| (*from, p[1])).collect::<Vec<_>>(), [(a.ip, LM_LEAVE)]);
    net.pass(10.5, &[&host]);
    assert!(net.lobby.rooms.is_empty()); // (its host is on, but advertises it no more)
}

#[test]
fn rates() {
    let mut net = Net::new();
    let (host, a) = (net.player(), net.player());
    net.room(&host, &[&a]);
    for _ in 0..2000 {
        net.data(&a, host.ip, b"x");
    }
    assert_eq!(net.datas(&host).len(), 1199); // (its JOIN was one)
    net.now += Duration::from_secs(1);
    for _ in 0..2000 {
        net.data(&a, host.ip, &[0; 1400]);
    }
    assert_eq!(net.datas(&host).len(), 800_000 / 1416);
}

// ---- who is in the room ----------------------------------------------------------------------------

#[test]
fn peers_are_told_and_never_where() {
    let mut net = Net::new();
    let mut host = net.player_with(|g| g.ext = true);
    let mut a = net.player_with(|g| g.ext = true);
    let old = net.player();
    net.pass(0.5, &[]);
    let session: Session = rand::random();
    net.advertise(&host, &session, &[]);
    for g in [&a, &old] {
        net.ldn(g, host.ip, LM_JOIN, &session);
    }
    net.advertise(&host, &session, &[a.ip, old.ip]);
    for _ in 0..5 {
        net.data(&host, a.ip, b"game");
        net.data(&a, host.ip, b"game");
    }
    net.pass(0.5, &[&host, &a, &old]);
    assert_eq!(net.peers(&mut host).unwrap(), [(a.ip, "P2".into(), 0), (old.ip, "P3".into(), 4)]);
    assert_eq!(net.peers(&mut a).unwrap(), [(host.ip, "P1".into(), 0), (old.ip, "P3".into(), 4)]);
    assert!(net.all(&old, PEERS).is_empty()); // (its game does not know them)
    net.pass(1.0, &[&host, &a]);
    assert!(net.peers(&mut host).is_none());
    host.have -= 1; // (as if the last had not come)
    net.ping(&host);
    assert_eq!(net.peers(&mut host).unwrap().len(), 2);

    for i in 0..41 {
        let inside: &[u32] = if i % 2 == 0 { &[a.ip] } else { &[a.ip, old.ip] }; // (a room changing fast)
        net.advertise(&host, &session, inside);
    }
    assert!(net.all(&a, PEERS).len() <= 1);
    net.pass(1.0, &[&host, &a]);
    net.inbox.clear();
    net.now += PEERS_GAP;
    a.have = 0;
    net.ping(&a);
    assert_eq!(net.peers(&mut a).unwrap(), [(host.ip, "P1".into(), 0)]); // (the last state, in the end)
    net.ldn(&a, host.ip, LM_LEAVE, &session);
    net.pass(0.5, &[&a]);
    assert_eq!(net.peers(&mut a).unwrap(), []);
}

// ---- version 3 -------------------------------------------------------------------------------------

#[test]
fn room_browser() {
    let mut net = Net::new();
    let mine = mods(&[("Alpha", 1)]);
    let mut hosts = Vec::new();
    let changes: [fn(&mut Game); 5] =
        [|_| {}, |g| g.sim += 1, |g| g.mods = mods(&[("Alpha", 2)]), |g| g.code = "elsewhere", |g| g.version = V2];
    for change in changes {
        let h = net.player_with(|g| {
            g.mods = mine.clone();
            change(g);
        });
        net.room(&h, &[]);
        hosts.push(h);
    }
    let p = net.player_with(|g| g.mods = mine.clone());
    let browse = |net: &mut Net, g: &Game| {
        net.send(g, g.packet(ROOMS).u64(g.cookie).u32(3).done());
        let rooms = net.all(g, ROOM_INFO);
        let end = net.first(g, ROOMS_END).unwrap();
        assert_eq!((u32_at(&end, 4), usize::from(end[8]), usize::from(u16_at(&end, 9))), (3, rooms.len(), rooms.len()));
        rooms
    };
    let rooms = browse(&mut net, &p);
    let heads: Vec<_> = rooms.iter().map(|r| (u32_at(r, 8), r[12], r[13], r[14])).collect();
    assert_eq!(heads, [(hosts[0].ip, 1, 8, 13), (hosts[1].ip, 1, 8, 5), (hosts[2].ip, 1, 8, 5)]);
    let r = &rooms[1];
    assert_eq!(
        (text(&r[15..47]), &r[47..87], u32_at(r, 87), &r[91..]),
        ("P2".into(), GAME_BUILD.as_bytes(), SIM + 1, &mine[..])
    );
    assert_eq!(browse(&mut net, &hosts[0])[0][14], 15); // (its own)

    assert_eq!(net.list(&p, b""), [hosts[0].ip]);
    assert_eq!(net.list(&p, &[1]), [hosts[0].ip, hosts[1].ip, hosts[2].ip]);
    net.send(&p, p.packet(LIST).u64(p.cookie).u32(7).u8(1).done());
    let tail = net.all(&p, LISTING)[1][12 + INFO..].to_vec();
    assert_eq!(tail, [GAME_BUILD.as_bytes(), &(SIM + 1).to_be_bytes(), &mine].concat());
    assert!(net.list(&hosts[4], b"").is_empty()); // (version 2 sees none of them)
}

#[test]
fn matchmaking() {
    let mut net = Net::new();
    let (a, b) = (net.player(), net.player());
    let other = net.player_with(|g| g.sim += 1);
    net.ask(&a, 1, 101);
    assert_eq!(net.state(&a).unwrap(), (101, 1, 0, 0, 0, "".into()));
    net.ask(&other, 1, 301);
    net.ask(&b, 1, 102);
    assert_eq!(net.state(&a).unwrap(), (101, 2, 1, 0, b.ip, "P2".into())); // (it waited longer: it hosts)
    assert_eq!(net.state(&b).unwrap(), (102, 2, 2, 0, a.ip, "P1".into()));
    assert_eq!(net.state(&other).unwrap().1, 1);
    let session = net.room_open(&a);
    assert_eq!(net.state(&b).unwrap().3, 1); // (the host's room is open)
    net.ldn(&b, a.ip, LM_JOIN, &session);
    assert!(net.lobby.take_fought().is_empty(), "not together yet");
    net.advertise(&a, &session, &[b.ip]);
    assert_eq!(net.state(&a).unwrap(), (101, 5, 1, 0, b.ip, "P2".into()));
    assert_eq!(net.state(&b).unwrap(), (102, 5, 2, 0, a.ip, "P1".into()));
    assert!(net.lobby.matches.is_empty());
    let pair = |n: u16| (format!("id{n}"), format!("P{n}"));
    assert_eq!(net.lobby.take_fought(), [[pair(1), pair(2)]], "together: the host first");
    assert!(net.lobby.take_fought().is_empty());
    assert_eq!(net.lobby.name_of("id2").as_deref(), Some("P2"));
    assert_eq!(net.lobby.name_of("nobody"), None);
}

#[test]
fn what_the_portal_sees() {
    let mut net = Net::new();
    let (a, b, c, d) = (net.player(), net.player(), net.player(), net.player());
    net.ask(&a, 1, 101);
    net.room(&b, &[&c]);
    let seen = net.lobby.seen();
    let room = Shown { kind: "room", state: "waiting", capacity: 8, players: vec!["P2".into(), "P3".into()] };
    assert_eq!(seen.lobbies, vec![room]);
    let idle = |n: u16, searching| Idle { account: format!("id{n}"), name: format!("P{n}"), searching };
    assert_eq!(seen.idle, vec![idle(1, true), idle(4, false)]);
    assert_eq!((seen.names.len(), seen.names["id3"].as_str()), (4, "P3"));
    let _ = d;
}

impl Net {
    fn room_open(&mut self, host: &Game) -> Session {
        let session: Session = rand::random();
        self.advertise(host, &session, &[]);
        session
    }
}

#[test]
fn searches_end() {
    let mut net = Net::new();
    let (a, b, c) = (net.player(), net.player(), net.player());
    net.ask(&a, 1, 1);
    net.ask(&b, 1, 2);
    net.inbox.clear();
    net.ask(&b, 0, 2);
    assert_eq!(net.state(&b).unwrap().1, 0);
    assert_eq!(net.state(&a).unwrap(), (1, 4, 1, 0, b.ip, "P2".into())); // (the other player left)

    net.now += Duration::from_secs(5);
    net.ask(&a, 1, 3);
    net.ask(&b, 2, 4); // (a rollback match is another kind)
    net.ask(&c, 1, 5);
    assert_eq!((net.state(&a).unwrap().1, net.state(&b).unwrap().1), (2, 1));
    net.leave(&c);
    assert_eq!(net.state(&a).unwrap().1, 4);
    net.pass(121.0, &[&a, &b]);
    assert_eq!(net.state(&b).unwrap(), (4, 3, 0, 0, 0, "".into())); // (nobody came)

    net.ask(&a, 1, 6);
    net.ask(&b, 1, 7);
    net.pass(181.0, &[&a, &b]);
    assert_eq!((net.state(&a).unwrap().1, net.state(&b).unwrap().1), (6, 6)); // (they never got together)
    assert!(net.lobby.take_fought().is_empty(), "pairings that fell through are no fights");
    for _ in 0..40 {
        net.ask(&a, 1, 8);
    }
    assert_eq!(net.all(&a, MATCH_STATE).len(), 8);
}

#[test]
fn rollback_on_the_public_code() {
    let mut net = Net::new();
    let [a, b, c] = [(); 3].map(|()| net.player_with(|g| g.code = PUBLIC));
    net.ask(&a, 2, 1);
    net.ask(&b, 2, 2);
    net.inbox.clear();
    net.rb(&c, a.ip, b"stranger");
    net.rb(&c, 0, b"to all");
    assert!(net.rbs(&a).is_empty() && net.rbs(&b).is_empty());
    net.rb(&a, b.ip, b"from a");
    assert_eq!(net.rbs(&b), [(a.ip, b"from a".to_vec())]);
    assert!(net.state(&a).is_none());
    net.rb(&b, a.ip, b"from b");
    assert_eq!((net.state(&a).unwrap().1, net.state(&b).unwrap().1), (5, 5));
    net.rb(&a, b.ip, b"still");
    assert_eq!(net.rbs(&b).len(), 1);
    net.room(&a, &[&c]);
    net.rb(&c, a.ip, b"in the room");
    assert_eq!(net.rbs(&a).len(), 1);
}

#[test]
fn rollback_on_a_private_code() {
    let mut net = Net::new();
    let (a, b, c) = (net.player(), net.player(), net.player());
    let other = net.player_with(|g| g.sim += 1);
    let old = net.player_with(|g| g.version = V2);
    net.rb(&a, 0, b"to all");
    net.rb(&a, b.ip, &[0; RB_MAX - 15]);
    net.rb(&a, b.ip, &[0; RB_MAX - 16]);
    net.rb(&a, other.ip, b"another key");
    net.rb(&old, a.ip, b"version 2 has none");
    assert_eq!(net.rbs(&b).iter().map(|(_, m)| m.len()).collect::<Vec<_>>(), [6, RB_MAX - 16]);
    assert_eq!(net.rbs(&c).len(), 1);
    assert!(net.rbs(&other).is_empty() && net.rbs(&a).is_empty());
    assert!(net.inbox.get(&old.at).is_none_or(Vec::is_empty));
}

/// Whatever comes, from a stranger or a player, it is never a crash, and nothing of a player who left stays.
#[test]
fn anything_at_all() {
    use rand::{rngs::StdRng, Rng, SeedableRng};
    let mut rng = StdRng::seed_from_u64(1);
    let mut net = Net::new();
    let players: Vec<Game> = (0..8)
        .map(|i| {
            net.player_with(|g| {
                (g.version, g.ext) = (if i < 2 { V2 } else { V3 }, true);
            })
        })
        .collect();
    let ips: Vec<u32> = players.iter().map(|g| g.ip).chain([0, BCAST, GATEWAY]).collect();
    let sessions: [Session; 4] = rng.gen();
    for step in 0..60_000 {
        let g = &players[rng.gen_range(0..players.len())];
        let to = ips[rng.gen_range(0..ips.len())];
        let session = sessions[rng.gen_range(0..4)];
        match rng.gen_range(0..14) {
            0 => net.send(g, g.join()),
            1 => drop(net.ping(g)),
            2 => {
                let inside: Vec<u32> = players.iter().map(|g| g.ip).filter(|ip| *ip != g.ip && rng.gen()).collect();
                net.advertise(g, &session, &inside[..inside.len().min(7)]);
            }
            3..=5 => net.ldn(g, to, rng.gen_range(0..10), &session),
            6 => net.data(g, to, b"game"),
            7 => net.ask(g, rng.gen_range(0..4), rng.gen_range(0..3)),
            8 => net.rb(g, to, b"message"),
            9 if rng.gen_ratio(1, 20) => net.leave(g),
            10 => {
                let mut junk: Vec<u8> = (0..rng.gen_range(0..200)).map(|_| rng.gen()).collect();
                junk.splice(0..0, [b'S', b'N', g.version, rng.gen_range(0..25)]);
                if rng.gen() && junk.len() >= 12 {
                    junk[4..12].copy_from_slice(&g.cookie.to_be_bytes());
                }
                net.send(g, junk);
            }
            11 => {
                let packet = g.join();
                net.send(g, packet[..rng.gen_range(0..packet.len())].to_vec());
            }
            _ => net.pass(0.5, &[]),
        }
        net.inbox.clear();
        if step % 50 == 0 {
            whole(&net.lobby);
        }
    }
    for g in &players {
        net.leave(g);
    }
    net.pass(200.0, &[]);
    let l = &net.lobby;
    assert!(l.clients.is_empty() && l.rooms.is_empty() && l.matches.is_empty() && l.groups.is_empty() && l.codes.is_empty());
    assert!(
        l.by_addr.is_empty() && l.by_account.is_empty() && l.per_host.is_empty() && l.gates.is_empty() && l.pending == 0
    );
}

/// The lobby's tables agree with each other.
fn whole(l: &Lobby) {
    assert_eq!((l.by_addr.len(), l.by_account.len()), (l.clients.len(), l.clients.len()));
    assert_eq!(l.pending, l.clients.values().filter(|c| !c.verified).count());
    assert_eq!(l.per_host.values().sum::<usize>(), l.clients.values().filter(|c| c.verified).count());
    for (ip, c) in &l.clients {
        assert!(c.hosts.is_none_or(|s| l.rooms[&s].owner == *ip));
        assert!(c.matched.is_none_or(|m| [l.matches[&m].host, l.matches[&m].guest].contains(ip)));
        assert_eq!(l.groups[&c.part].searching.contains(ip), c.searching_since.is_some());
    }
    for (session, r) in &l.rooms {
        assert_eq!(l.clients[&r.owner].hosts.as_ref(), Some(session));
    }
    for m in l.matches.values() {
        assert!(l.clients[&m.host].matched.is_some() && l.clients[&m.guest].matched == l.clients[&m.host].matched);
    }
    for (part, g) in &l.groups {
        assert_eq!(g.rooms, l.rooms.values().filter(|r| l.clients[&r.owner].part == *part).count());
    }
}

// ---- the game's own Online mode --------------------------------------------------------------------
const PIA: [u8; 4] = [0x32, 0xab, 0x98, 0x64];

fn datagram(g: &Game, dst: u32, sport: u16, dport: u16, body: &[u8]) -> Vec<u8> {
    g.packet(DATA).u32(g.ip).u32(dst).u16(sport).u16(dport).bytes(body).done()
}

#[test]
fn the_nat_check() {
    let mut n = Net::new();
    let g = n.player();
    for (kind, to, asked, answers) in [
        (101, GATEWAY, 10025, 10025),
        (102, GATEWAY, 10025, 10125),
        (102, GATEWAY, 10125, 10025),
        (103, NAT_CHECK_SECOND, 10025, 10025),
    ] {
        n.send(&g, datagram(&g, to, 5000, asked, &Out(Vec::new()).u32(kind).u64(0).u32(0).done()));
        let answer = Out(Vec::new()).u32(kind).u32(5000).u32(g.ip).u32(0).done();
        let expected = g.packet(DATA).u32(to).u32(g.ip).u16(answers).u16(5000).bytes(&answer).done();
        assert_eq!(n.all(&g, DATA), [expected], "{kind}");
    }
    for bad in [&[0; 4][..], &[0; 16]] {
        n.send(&g, datagram(&g, GATEWAY, 5000, 10025, bad));
        assert!(n.all(&g, DATA).is_empty());
    }
}

#[test]
fn two_the_game_server_put_together() {
    let mut n = Net::new();
    let (a, b, c) = (n.player(), n.player(), n.player());
    n.lobby.take_events();
    let pair = (a.ip, b.ip);
    n.lobby.set_together(Box::new(move |x, y| (x, y) == pair || (y, x) == pair));
    for (from, to, carried) in [(&a, &b, true), (&b, &a, true), (&a, &c, false), (&c, &b, false)] {
        let p = datagram(from, to.ip, 5000, 6000, &PIA);
        n.send(from, p.clone());
        assert_eq!(n.all(to, DATA), if carried { vec![p] } else { vec![] });
    }
    for _ in 0..2 {
        n.send(&a, datagram(&a, GATEWAY, 5555, 33335, &PIA));
    }
    n.send(&b, datagram(&b, GATEWAY, 5555, 33335, b"else"));
    assert_eq!(n.lobby.take_events(), [Event::PlaysOn(a.ip, 5555); 2]);
    let seat = |g: &Game, host: [u8; 4]| n.lobby.seat(g.ip, host.into());
    let (here, there) = (seat(&a, [127, 0, 0, 1]).unwrap(), seat(&b, [127, 0, 0, 1]).unwrap());
    assert_eq!((here.account.as_str(), here.name.as_str(), &here.partition), ("id1", "P1", &there.partition));
    assert_eq!(seat(&a, [127, 0, 0, 2]), None);
    n.lobby.received(&a.packet(LEAVE).u64(a.nonce).done(), a.at, n.now);
    assert_eq!(n.lobby.take_events(), [Event::Left(a.ip)]);
    let other = n.player_with(|g| g.code = "another");
    assert_ne!(n.lobby.seat(other.ip, [127, 0, 0, 1].into()).unwrap().partition, there.partition);
}

#[test]
fn a_barred_account_is_out_and_stays_out() {
    let mut net = Net::new();
    let (barred, other) = (net.player(), net.player());
    let mut accounts = net.lobby.accounts();
    accounts.sort();
    assert_eq!(accounts, ["id1", "id2"]);
    assert!(net.lobby.bar("id1", unix() + 600));
    net.collect();
    assert_eq!(net.first(&barred, REJECT).unwrap()[12], TICKET, "told why");
    assert_eq!(net.lobby.accounts(), ["id2"]);
    net.refused(&barred, TICKET, BARRED); // (its ticket still good: refused all the same)
    assert!(!net.lobby.bar("id9", unix() + 600), "nobody of that account in");
    net.lobby.unbar("id1");
    let mut back = barred.clone();
    net.enter(&mut back);
    assert_eq!(net.lobby.accounts().len(), 2);
    let _ = other;
}

#[test]
fn a_bar_ends() {
    let mut net = Net::new();
    let g = net.game();
    net.lobby.bar("id1", unix().saturating_sub(1));
    let mut g = g;
    net.enter(&mut g);
    assert_eq!(net.lobby.accounts(), ["id1"]);
}

// ---- flooding ------------------------------------------------------------------------------------
impl Net {
    /// `g` sends `per_sec` LISTs a second for `secs`, pinging and swept every second as a game is. Whether it was told
    /// why it is put out, and when (seconds from the start).
    fn flood(&mut self, g: &Game, per_sec: u32, secs: u32, alive: &[&Game]) -> Option<(f64, String)> {
        let start = self.now;
        for i in 0..per_sec * secs {
            self.now += Duration::from_secs_f64(1.0 / f64::from(per_sec));
            self.send(g, g.packet(LIST).u64(g.cookie).u32(i).done());
            if i % per_sec == 0 {
                for x in std::iter::once(g).chain(alive.iter().copied()) {
                    self.ping(x);
                }
                self.lobby.sweep(self.now);
                self.collect();
            }
            if let Some(r) = self.first(g, REJECT) {
                return Some(((self.now - start).as_secs_f64(), text(&r[13..])));
            }
        }
        None
    }
}

#[test]
fn a_games_own_traffic_is_no_flood() {
    let mut net = Net::new();
    let (a, b) = (net.player(), net.player());
    for i in 0..120 * 60 {
        net.now += Duration::from_micros(8333);
        net.data_as(&a, a.ip, b.ip, (5, 5), &[1; 300]); // (a match's)
        if i % 120 == 0 {
            net.lobby.sweep(net.now);
            net.ping(&a);
            net.ping(&b);
        }
    }
    net.pass(1.0, &[&a, &b]);
    for _ in 0..20 {
        net.list(&a, b""); // (4 a second)
    }
    assert!(!net.lobby.flood.sustained("account id1"));
    assert_eq!(net.lobby.status().online, 2);
}

#[test]
fn a_flood_is_only_watched_by_default() {
    let mut net = Net::new();
    let a = net.player();
    assert_eq!(net.flood(&a, 40, 90, &[]), None, "never put out");
    assert!(net.lobby.flood.sustained("account id1"), "logged: would kick");
    assert_eq!(net.lobby.accounts(), ["id1"]);
}

#[test]
fn a_flood_enforced_kicks_and_times_out() {
    let mut net = Net::new();
    net.lobby.o.flood = Mode::Enforce;
    let (a, b) = (net.player(), net.player());
    let (at, why) = net.flood(&a, 40, 90, &[&b]).expect("put out");
    assert!((35.0..50.0).contains(&at), "after {at} s");
    assert_eq!(why, "too many calls to the server: try again in 10 min");
    assert_eq!(net.lobby.accounts(), ["id2"], "the other stays");
    net.refused(&a, TICKET, "too many calls to the server: try again in 10 min");
    net.pass(5.0 * 60.0, &[&b]);
    net.refused(&a, TICKET, "too many calls to the server: try again in 5 min");
    net.pass(5.0 * 60.0, &[&b]);
    let mut back = a.clone();
    net.enter(&mut back);
    assert_eq!(net.lobby.status().online, 2, "back after 10 min");
    let (_, why) = net.flood(&back, 40, 90, &[&b]).expect("put out again");
    assert_eq!(why, "too many calls to the server: try again in 1 h", "strike 2");
}

#[test]
fn calls_from_beside_the_lobby_count_with_its_own() {
    let mut net = Net::new();
    net.lobby.o.flood = Mode::Enforce;
    let a = net.player();
    let who = Caller::Player { account: "id1", name: "P1", from: a.at.ip() };
    let mut refused = None;
    for i in 0..60 * 40 {
        net.now += Duration::from_millis(25);
        if let Err(why) = net.lobby.call(who, "http /mastery/me", net.now) {
            refused.get_or_insert((i, why));
        }
        if i % 40 == 0 {
            net.ping(&a);
        }
    }
    let (first, _) = refused.expect("over the budget: refused");
    assert!((300..500).contains(&first), "the burst is let through: {first}");
    assert!(net.lobby.accounts().is_empty(), "kicked from the lobby");
    assert!(net.first(&a, REJECT).is_some(), "and told");
    let local = Caller::Address([127, 0, 0, 1].into());
    assert!((0..5000).all(|_| net.lobby.call(local, "http /status.json", net.now).is_ok()), "this machine's");
    let stranger = Caller::Address([192, 0, 2, 7].into());
    assert!((0..5000).any(|_| net.lobby.call(stranger, "signin", net.now).is_err()), "by address before sign-in");
    net.lobby.o.flood = Mode::Off;
    assert!(net.lobby.call(stranger, "signin", net.now).is_ok());
}
