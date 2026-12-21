// SPDX-License-Identifier: GPL-3.0-or-later
//! The sockets: the lobby's UDP port, and the TCP port of the same number. A game connects there for two things, told
//! apart by its first bytes: HTTP, and the streams of the game's own Online mode (`SSBUNEX1`).

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use opensmashmp_lobby::{Lobby, Options, Status};
use opensmashmp_rules::Results;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{watch, Semaphore};
use tokio::time::{interval, timeout, MissedTickBehavior};
use tracing::{debug, warn};

use crate::online::{locked, Online, PREFACE};
use crate::pages;

/// An HTTP request and its answer, in all; how many at once, and from one address.
const REQUEST_TIME: Duration = Duration::from_secs(10);
const PREFACE_TIME: Duration = Duration::from_secs(5);
const MAX_REQUESTS: usize = 64;
const REQUESTS_PER_HOST: usize = 8;
const SWEEP: Duration = Duration::from_secs(1);
const SOCKET_BUFFER: usize = 4 << 20;

pub struct Server {
    udp: UdpSocket,
    tcp: TcpListener,
    lobby: Arc<Mutex<Lobby>>,
    online: Arc<Online>,
    status: watch::Sender<Status>,
    pages: Router,
}

impl Server {
    /// Port 0: any that is free.
    pub async fn bind(ip: IpAddr, port: u16, o: Options, results: Results) -> io::Result<Self> {
        // Port 0: the free TCP port may be one Windows keeps for UDP (Hyper-V's reserved ranges); then another.
        let mut tries = if port == 0 { 20 } else { 1 };
        let (tcp, udp) = loop {
            let tcp = TcpListener::bind((ip, port)).await?;
            match UdpSocket::bind(tcp.local_addr()?).await {
                Ok(udp) => break (tcp, udp),
                Err(_) if tries > 1 => tries -= 1,
                Err(e) => return Err(e),
            }
        };
        // (a match is 60 packets a second from each player; a burst must wait here, not be lost)
        let socket = socket2::SockRef::from(&udp);
        let _ = socket.set_recv_buffer_size(SOCKET_BUFFER);
        let _ = socket.set_send_buffer_size(SOCKET_BUFFER);
        let (status, seen) = watch::channel(Status::default());
        let (secret, results) = (o.secret.clone(), Arc::new(Mutex::new(results)));
        let lobby = Arc::new(Mutex::new(Lobby::new(o)));
        let online = Arc::new(Online::new(lobby.clone(), results.clone()).await?);
        let pages = pages::router(secret, results, seen, online.clone(), lobby.clone());
        Ok(Server { udp, tcp, lobby, online, status, pages })
    }

    /// What the lobby counts, and the game's Online mode.
    pub fn watch(&self) -> (watch::Receiver<Status>, Arc<Online>) {
        (self.status.subscribe(), self.online.clone())
    }

    pub fn lobby(&self) -> Arc<Mutex<Lobby>> {
        self.lobby.clone()
    }

    pub fn at(&self) -> SocketAddr {
        self.udp.local_addr().expect("a bound socket")
    }

    pub async fn run(self) {
        tokio::join!(
            datagrams(self.udp, self.lobby, self.online.clone(), self.status),
            streams(self.tcp, self.online, self.pages)
        );
    }
}

async fn datagrams(udp: UdpSocket, lobby: Arc<Mutex<Lobby>>, online: Arc<Online>, status: watch::Sender<Status>) {
    let settled = |lobby: &mut Lobby| {
        lobby.take_events().into_iter().for_each(|e| online.happened(e));
        lobby.take_departed().into_iter().for_each(|(account, from)| online.departed(account, from));
        lobby.take_out()
    };
    let mut sweep = interval(SWEEP);
    sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut buf = vec![0; 65536];
    loop {
        let out = tokio::select! {
            biased; // (a flood of packets must not keep players from timing out)
            _ = sweep.tick() => {
                let mut lobby = locked(&lobby);
                lobby.sweep(Instant::now());
                let now = lobby.status();
                status.send_if_modified(|s| std::mem::replace(s, now) != now);
                settled(&mut lobby)
            }
            got = udp.recv_from(&mut buf) => match got {
                Ok((n, from)) => {
                    let mut lobby = locked(&lobby);
                    lobby.received(&buf[..n], from, Instant::now());
                    settled(&mut lobby)
                }
                // (Windows: an earlier packet went to a game that had closed)
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => continue,
                Err(e) => {
                    warn!("UDP: {e}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
        };
        for (to, packet) in out {
            if let Err(e) = udp.send_to(&packet, to).await {
                debug!("to {to}: {e}");
            }
        }
    }
}

/// The connections open from each address, at most [`REQUESTS_PER_HOST`].
#[derive(Clone, Default)]
struct Hosts(Arc<Mutex<HashMap<IpAddr, usize>>>);

struct Place(Hosts, IpAddr);

impl Hosts {
    fn enter(&self, host: IpAddr) -> Option<Place> {
        let mut open = self.0.lock().expect("not poisoned");
        let n = open.entry(host).or_default();
        // (the HTTPS front on this machine brings everybody's)
        if *n >= REQUESTS_PER_HOST && !host.is_loopback() {
            return None;
        }
        *n += 1;
        Some(Place(self.clone(), host))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut open = self.0 .0.lock().expect("not poisoned");
        if let Some(n) = open.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.1);
            }
        }
    }
}

async fn streams(tcp: TcpListener, online: Arc<Online>, pages: Router) {
    let (hosts, room) = (Hosts::default(), Arc::new(Semaphore::new(MAX_REQUESTS)));
    loop {
        let (stream, from) = match tcp.accept().await {
            Ok(got) => got,
            Err(e) => {
                warn!("TCP: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let (Some(place), Ok(permit)) = (hosts.enter(from.ip()), room.clone().try_acquire_owned()) else {
            continue; // (closed)
        };
        let (online, pages) = (online.clone(), pages.clone());
        tokio::spawn(async move {
            let held = (place, permit);
            match timeout(PREFACE_TIME, is_nex(&stream)).await {
                Ok(Ok(false)) => http(stream, from, pages).await,
                Ok(Ok(true)) => online.serve(stream, from, PREFACE_TIME, held).await,
                Ok(Err(_)) | Err(_) => {}
            }
        });
    }
}

/// Whether a connection starts as a game's Online stream; what it sent stays unread.
async fn is_nex(stream: &TcpStream) -> io::Result<bool> {
    let mut head = [0; PREFACE.len()];
    loop {
        let n = stream.peek(&mut head).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if head[..n] != PREFACE[..n] {
            return Ok(false);
        }
        if n == head.len() {
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(20)).await; // (a part of it: the rest is on its way)
    }
}

pub async fn http(stream: TcpStream, from: SocketAddr, pages: Router) {
    let pages = pages.layer(axum::Extension(pages::From(from.ip())));
    let mut http = hyper::server::conn::http1::Builder::new();
    http.keep_alive(false).timer(TokioTimer::new()).header_read_timeout(PREFACE_TIME).max_buf_size(16 * 1024);
    let answer = http.serve_connection(TokioIo::new(stream), TowerToHyperService::new(pages));
    let _ = timeout(REQUEST_TIME, answer).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use opensmashmp_lobby::{ticket, wire};
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const SECRET: &[u8] = b"a test secret, of these tests only";

    struct Db(PathBuf);

    impl Drop for Db {
        fn drop(&mut self) {
            for end in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{end}", self.0.display()));
            }
        }
    }

    async fn server(name: &str) -> (SocketAddr, Db) {
        let file = std::env::temp_dir().join(format!("opensmashmp-{name}-{}.db", std::process::id()));
        let results = Results::open(&file).unwrap();
        let s = Server::bind([127, 0, 0, 1].into(), 0, Options::new(SECRET.to_vec()), results).await.unwrap();
        let at = s.at();
        tokio::spawn(s.run());
        (at, Db(file))
    }

    fn sign(account: &str, name: &str) -> String {
        ticket::sign(SECRET, &format!("{account}|{name}|9999999999"))
    }

    async fn raw(at: SocketAddr, request: &[u8]) -> Vec<u8> {
        let mut s = TcpStream::connect(at).await.unwrap();
        s.write_all(request).await.unwrap();
        let mut answer = Vec::new();
        let _ = timeout(Duration::from_secs(10), s.read_to_end(&mut answer)).await.expect("closed in time");
        answer
    }

    /// (status, body) of a request from a player at `host`, as the HTTPS front passes it on.
    async fn ask(at: SocketAddr, method: &str, path: &str, ticket: &str, host: &str, body: &str) -> (u16, Value) {
        let n = body.len();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nX-OpenSmash-Ticket: {ticket}\r\n\
            X-Forwarded-For: 203.0.113.9, {host}\r\nContent-Length: {n}\r\n\r\n{body}"
        );
        let answer = String::from_utf8(raw(at, request.as_bytes()).await).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").expect("an answer");
        assert!(head.to_lowercase().contains("access-control-allow-origin: *"), "{head}");
        (head[9..12].parse().unwrap(), serde_json::from_str(body).unwrap_or(Value::Null))
    }

    fn report(me: u32) -> String {
        let data = json!({"id": "00000000000000aa", "mode": "quickplay", "players": 2, "seconds": 180, "ranked": false,
            "net": "rollback", "via": "lobby", "exact": true, "mastery": {"v": 1, "me": me, "end": "normal", "left": -1,
            "stock_start": 3, "players": [{"slot": 0, "fighter": "mario", "stocks": 2, "place": 1},
            {"slot": 1, "fighter": "fox", "stocks": 0, "place": 2}]}});
        json!({"player": "0", "t": 1, "sig": "0", "data": data.to_string()}).to_string()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn results_over_http() {
        let (at, _db) = server("http").await;
        let (ann, bee) = (sign("id-ann", "Ann"), sign("id-bee", "Bee"));
        let (a, b) = ("192.0.2.1", "192.0.2.2");
        let (code, d) = ask(at, "POST", "/match/played", &ann, a, &report(0)).await;
        assert_eq!((code, d), (200, json!({"ok": true, "counted": true, "mastery": "waiting"})));
        let (code, d) = ask(at, "POST", "/match/played", &bee, b, &report(1)).await;
        assert_eq!((code, d), (200, json!({"ok": true, "counted": false, "mastery": "counted"})));
        let (code, d) = ask(at, "GET", "/mastery/me", &ann, a, "").await;
        assert_eq!((code, &d["total"], &d["region"]), (200, &json!(170), &json!("infinity")));
        let (code, d) = ask(at, "GET", "/mastery.json?x=1", "", a, "").await;
        assert_eq!((code, &d["total"][1]["name"]), (200, &json!("Bee")));
        assert!(!d.to_string().contains("id-"));
        let (code, d) = ask(at, "GET", "/status.json", "", a, "").await;
        assert_eq!((code, &d["online"], &d["matches"]["total"]), (200, &json!(0), &json!(1)));
        assert_eq!(ask(at, "POST", "/match/played", &ann, a, &report(0)).await.0, 429);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refused_over_http() {
        let (at, _db) = server("refused").await;
        let good = sign("id-ann", "Ann");
        for bad in
            ["", "x", &ticket::sign(SECRET, "id-ann|Ann|5"), &ticket::sign(b"another secret", "id-ann|Ann|9999999999")]
        {
            assert_eq!(ask(at, "GET", "/mastery/me", bad, "192.0.2.1", "").await.0, 403);
            assert_eq!(ask(at, "POST", "/match/played", bad, "192.0.2.1", &report(0)).await.0, 403);
        }
        assert_eq!(ask(at, "POST", "/match/played", &good, "192.0.2.2", "{}").await.0, 400);
        assert_eq!(ask(at, "POST", "/match/played", &good, "192.0.2.2", &"x".repeat(5000)).await.0, 413);
        assert_eq!(ask(at, "GET", "/match/played", &good, "192.0.2.2", "").await.0, 405);
        assert_eq!(ask(at, "GET", "/gsp/me", &good, "192.0.2.2", "").await.0, 404);
        let mut last = 0;
        for _ in 0..40 {
            last = ask(at, "GET", "/mastery/me", &good, "192.0.2.3", "").await.0;
        }
        assert_eq!(last, 429);
        // (nobody of the lobby's is at 10.13.0.2)
        let stream = [&PREFACE[..], &[10, 13, 0, 2, 0, 1, 0xEA, 0x60, 0x80]].concat();
        assert_eq!(raw(at, &stream).await, b"");
    }

    /// Two games in a room, over the real port.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_match_through_the_relay() {
        let (at, _db) = server("relay").await;
        let mut games = Vec::new();
        for name in ["ann", "bee"] {
            let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            s.connect(at).await.unwrap();
            let t = sign(name, name);
            let join = wire::Out::new(wire::V2, wire::JOIN).u64(7).field(b"smash", 32).field(b"", 32);
            let join = join.field(opensmashmp_lobby::GAME_BUILD.as_bytes(), 40).bytes(b"WS").u32(1).u8(0);
            let join = join.bytes(b"TK").u16(t.len() as u16).bytes(t.as_bytes()).bytes(b"CV").u16(2).done();
            s.send(&join).await.unwrap();
            let w = next(&s, wire::WELCOME).await;
            let (ip, cookie) = (wire::u32_at(&w, 12), wire::u64_at(&w, 16));
            s.send(&wire::Out::new(wire::V2, wire::PING).u64(7).u64(1).u64(cookie).u16(9).done()).await.unwrap();
            next(&s, wire::PONG).await;
            games.push((s, ip));
        }
        let [(host, host_ip), (guest, guest_ip)] = &games[..] else { unreachable!() };
        let data = |src: u32, dst: u32, port: u16, body: &[u8]| {
            wire::Out::new(wire::V2, wire::DATA).u32(src).u32(dst).u16(port).u16(port).bytes(body).done()
        };
        let advert = |stations: &[u32]| {
            let mut m = vec![0; 4 + wire::INFO];
            m[..2].copy_from_slice(&[b'L', wire::LM_ADVERTISE]);
            let info = &mut m[4..];
            info[wire::INFO_SESSION] = 1;
            (info[wire::INFO_MOST], info[wire::INFO_COUNT]) = (8, 1 + stations.len() as u8);
            for (i, ip) in std::iter::once(host_ip).chain(stations).enumerate() {
                let node = &mut info[wire::INFO_NODES + wire::NODE * i..];
                node[..4].copy_from_slice(&ip.to_le_bytes());
                node[0xB] = 1;
            }
            data(*host_ip, wire::BROADCASTS[0], wire::LDN_PORT, &m)
        };
        host.send(&advert(&[])).await.unwrap();
        let mut ask = vec![b'L', wire::LM_JOIN, 0, 0, 1];
        ask.resize(20, 0);
        tokio::time::sleep(Duration::from_millis(50)).await; // (two sockets: no order between them)
        guest.send(&data(*guest_ip, *host_ip, wire::LDN_PORT, &ask)).await.unwrap();
        next(host, wire::DATA).await;
        host.send(&advert(&[*guest_ip])).await.unwrap();
        next(guest, wire::DATA).await;
        for n in 0..200u8 {
            let (there, back) = (data(*host_ip, *guest_ip, 5, &[n; 900]), data(*guest_ip, *host_ip, 5, &[n; 900]));
            host.send(&there).await.unwrap();
            assert_eq!(next(guest, wire::DATA).await, there);
            guest.send(&back).await.unwrap();
            assert_eq!(next(host, wire::DATA).await, back);
        }
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let d = self::ask(at, "GET", "/status.json", "", "192.0.2.1", "").await.1;
        assert_eq!((&d["online"], &d["rooms"], &d["playing"]), (&json!(2), &json!(1), &json!(2)));
    }

    async fn next(s: &UdpSocket, kind: u8) -> Vec<u8> {
        let mut buf = vec![0; 2048];
        loop {
            let n = timeout(Duration::from_secs(3), s.recv(&mut buf)).await.expect("an answer").unwrap();
            if buf[3] == kind {
                return buf[..n].to_vec();
            }
        }
    }
}
