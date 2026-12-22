// SPDX-License-Identifier: GPL-3.0-or-later
//! Signing in with an Infinity account: the player's pass in, a lobby ticket out.
//!
//! `POST /signin/v1/ticket`, with `Authorization: Bearer <pass>` and no body, answers `{"ticket", "expires", "name"}`:
//! a lobby ticket ([`opensmashmp_lobby::ticket`]) for the pass's account, under its gamertag, for
//! [`Players::ticket_secs`]. The pass (an identity token) must be made out to this server.
//!
//! This is served on a listener of its own, on this machine only: an HTTPS front sends it there, so passes never cross
//! the internet in the clear and the lobby's public port never takes one.
//!
//! The Infinity SDK checks the pass, and asks every 30 seconds which of those who signed in may not play any more
//! (banned, account deleted). They are barred ([`Players::keep`]): put out of the lobby, and the tickets they still hold
//! are refused. A new sign-in, which the network allows only once they may play, lifts it.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Router};
use infinity::{code, server::Server};
use opensmashmp_lobby::{ticket, Bucket, Caller, Lobby};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tracing::{info, warn};

use crate::online::locked;
use crate::pages::From;

/// Tickets a second from one address, and how many at once.
const PER_ADDRESS: (f64, f64) = (1.0, 20.0);
/// For one account: one every 10 seconds, 6 at once (the game asks again only when its ticket is near its end).
const PER_ACCOUNT: (f64, f64) = (0.1, 6.0);
const MAX_KEPT: usize = 4096;

/// The players who signed in here.
pub struct Players {
    server: Arc<Server>,
    ticket_secs: u64,
    /// Each one's account, and until when their last ticket holds (unix seconds).
    seated: Mutex<HashMap<String, u64>>,
}

fn unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Players {
    pub fn new(server: Arc<Server>, ticket_secs: u64) -> Self {
        Players { server, ticket_secs, seated: Mutex::default() }
    }

    fn seated(&self) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
        self.seated.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Those who are not in the lobby, and whose tickets have ended, are not asked about any more.
    fn forget(&self, in_lobby: &[String], now: u64) {
        self.seated().retain(|account, until| {
            let stays = *until > now || in_lobby.contains(account);
            if !stays {
                self.server.left(account);
            }
            stays
        });
    }

    /// Runs for good: the players who may not play any more are barred.
    pub async fn keep(self: Arc<Self>, lobby: Arc<Mutex<Lobby>>) {
        let mut every = tokio::time::interval(Duration::from_secs(1));
        loop {
            every.tick().await;
            while let Some(gone) = self.server.gone() {
                let was_in = locked(&lobby).bar(&gone.id, unix() + self.ticket_secs + 60);
                self.seated().remove(&gone.id);
                info!(account = gone.id, name = gone.name, was_in, "may not play any more: barred");
            }
            let in_lobby = locked(&lobby).accounts();
            self.forget(&in_lobby, unix());
        }
    }
}

struct Shared {
    players: Arc<Players>,
    secret: Vec<u8>,
    rates: Mutex<HashMap<String, Bucket>>,
    lobby: Option<Arc<Mutex<Lobby>>>,
}

impl Shared {
    fn allowed(&self, key: String, (rate, burst): (f64, f64), now: Instant) -> bool {
        let mut rates = self.rates.lock().unwrap_or_else(|p| p.into_inner());
        if rates.len() > MAX_KEPT {
            rates.retain(|_, b| b.idle_for(now).as_secs_f64() < 60.0);
        }
        rates.entry(key).or_insert_with(|| Bucket::new(rate, burst, now)).take(now, 1.0)
    }

    /// A sign-in counted against its caller for flooding ([`opensmashmp_lobby::flood`]): before the token is read, its
    /// address; then its account, which a timeout for flooding keeps from signing in.
    fn counted(&self, who: Caller<'_>, now: Instant) -> Result<(), Refused> {
        let Some(lobby) = &self.lobby else { return Ok(()) };
        locked(lobby)
            .call(who, "signin", now)
            .map_err(|_| Refused(StatusCode::TOO_MANY_REQUESTS, "too many calls to the server: try again later"))
    }
}

/// An answer that is not a ticket.
struct Refused(StatusCode, &'static str);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, [(header::CONTENT_TYPE, "application/json")], json!({"error": self.1}).to_string()).into_response()
    }
}

pub fn router(players: Arc<Players>, secret: Vec<u8>, lobby: Arc<Mutex<Lobby>>) -> Router {
    let shared = Shared { players, secret, rates: Mutex::default(), lobby: Some(lobby) };
    let none = || async { Refused(StatusCode::NOT_FOUND, "not found") };
    let method = || async { Refused(StatusCode::METHOD_NOT_ALLOWED, "method not allowed") };
    Router::new()
        .route("/signin/v1/ticket", post(signed_in).fallback(method))
        .fallback(none)
        .layer(axum::extract::DefaultBodyLimit::max(1024))
        .layer(axum::middleware::from_fn(whose))
        .with_state(Arc::new(shared))
}

/// The caller's address: as the HTTPS front on this machine names it (it sets `CF-Connecting-IP` to the peer it took
/// the request from), or the connection's.
async fn whose(Extension(From(peer)): Extension<From>, mut request: Request, next: Next) -> Response {
    let ip = caller(peer, request.headers());
    request.extensions_mut().insert(From(ip));
    next.run(request).await
}

fn caller(peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    let named = |name: &str| {
        let value = headers.get_all(name).iter().next_back()?.to_str().ok()?;
        value.rsplit(',').next()?.trim().parse::<IpAddr>().ok()
    };
    let front = peer.is_loopback().then(|| named("cf-connecting-ip").or_else(|| named("x-forwarded-for"))).flatten();
    front.unwrap_or(peer)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token.trim()).filter(|t| !t.is_empty())
}

/// The lobby ticket of a signed-in player, as the lobby reads it.
fn ticket_for(secret: &[u8], account: &str, name: &str, now: u64, secs: u64) -> Option<(String, u64)> {
    let expires = now + secs;
    let signed = ticket::sign(secret, &format!("{account}|{name}|{expires}|{now}"));
    let read = ticket::check(secret, Some(signed.as_bytes()), now).ok()?;
    (read.account == account && read.name == name).then_some((signed, expires))
}

async fn signed_in(State(shared): State<Arc<Shared>>, Extension(From(ip)): Extension<From>, headers: HeaderMap) -> Response {
    match ticket(&shared, ip, &headers) {
        Ok(answer) => {
            ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")], answer.to_string())
                .into_response()
        }
        Err(refused) => refused.into_response(),
    }
}

fn ticket(shared: &Shared, ip: IpAddr, headers: &HeaderMap) -> Result<Value, Refused> {
    let now = Instant::now();
    if !shared.allowed(format!("ip {ip}"), PER_ADDRESS, now) {
        return Err(Refused(StatusCode::TOO_MANY_REQUESTS, "too many requests"));
    }
    shared.counted(Caller::Address(ip), now)?;
    let pass = bearer(headers).ok_or(Refused(StatusCode::UNAUTHORIZED, "no identity token"))?;
    let players = &shared.players;
    let who = players.server.check(pass).map_err(|e| match e {
        code::WAIT => Refused(StatusCode::SERVICE_UNAVAILABLE, "sign-in is unavailable: try again later"),
        _ => Refused(StatusCode::UNAUTHORIZED, "the identity token is not valid here, or has expired"),
    })?;
    // What is kept for a player is kept under the account id; the gamertag can change hands.
    let account = who.id.as_str();
    if !shared.allowed(format!("account {account}"), PER_ACCOUNT, now) {
        return Err(Refused(StatusCode::TOO_MANY_REQUESTS, "too many requests"));
    }
    shared.counted(Caller::Player { account, name: &who.name, from: ip }, now)?;
    let (signed, expires) = ticket_for(&shared.secret, account, &who.name, unix(), players.ticket_secs)
        .ok_or(Refused(StatusCode::FORBIDDEN, "this account cannot play here"))?;
    players.server.entered(pass);
    players.seated().insert(account.into(), expires);
    if let Some(lobby) = &shared.lobby {
        locked(lobby).unbar(account); // (the network gave them a new pass: they may play)
    }
    info!(name = who.name, %ip, "signed in");
    Ok(json!({"ticket": signed, "expires": expires, "name": who.name}))
}

/// Serves `router` on `at`, which must be on this machine.
pub async fn listen(at: SocketAddr) -> io::Result<TcpListener> {
    if !at.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "it takes identity tokens: on this machine only (127.0.0.1)",
        ));
    }
    TcpListener::bind(at).await
}

pub async fn serve(tcp: TcpListener, router: Router) {
    loop {
        match tcp.accept().await {
            Ok((stream, from)) => {
                tokio::spawn(crate::net::http(stream, from, router.clone()));
            }
            Err(e) => {
                warn!("sign-in: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Json;
    use ed25519_dalek::SigningKey;
    use identity_token::Issuer;
    use infinity::server::Config;

    const SECRET: &[u8] = b"a test secret, of these tests only";
    const ME: &str = "https://opensmashmp.example.net";
    const UID: &str = "0123456789abcdef0123456789abcdef";
    const IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 5));

    /// This server, and the network it asks: a made-up one on this computer.
    struct Here {
        s: Shared,
        issuer: Issuer,
        dir: std::path::PathBuf,
    }

    impl Drop for Here {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn here(name: &str) -> Here {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let network = format!("http://{}", tcp.local_addr().unwrap());
        let issuer = Issuer::new(&network, "k1", SigningKey::from_bytes(&[7; 32]), 600);
        let keys = json!({"issuer": network, "keys": [{"kid": "k1", "publicKey": issuer.public_key_b64()}]});
        // Bob is banned.
        let check = |Json(b): Json<Value>| async move {
            let bobs = |t: &Value| infinity::token::account_of(t.as_str().unwrap()).as_deref() == Some("bob");
            let at = b["tokens"].as_array().unwrap().iter().position(bobs);
            let gone: Vec<Value> = at.into_iter().map(|n| json!({"index": n, "name": "Bob", "reason": "BANNED"})).collect();
            Json(json!({"gone": gone, "unread": []}))
        };
        let app = Router::new()
            .route("/identity/v1/keys", get(|| async { Json(keys) }))
            .route("/identity/v1/seats/check", post(check));
        tokio::spawn(async move { axum::serve(tcp, app).await });
        let dir = std::env::temp_dir().join(format!("opensmashmp-signin-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = Config {
            game: "opensmashmp".into(),
            version: "1".into(),
            address: ME.into(),
            key_file: dir.join("server.key"),
            identity: network,
            ..Config::default()
        };
        let players = Arc::new(Players::new(Arc::new(Server::open(config).unwrap()), 600));
        let h = Here { s: Shared { players, secret: SECRET.to_vec(), rates: Mutex::default(), lobby: None }, issuer, dir };
        // (the network's keys come in a moment)
        let first = h.issuer.sign("x", "x", "First", ME, unix());
        while h.s.players.server.check(&first) == Err(code::WAIT) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        h
    }

    fn asking(token: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        h
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pass_becomes_a_ticket() {
        let h = here("ticket").await;
        let answer = ticket(&h.s, IP, &asking(&h.issuer.sign("ann", UID, "Ann", ME, unix()))).ok().unwrap();
        let t = answer["ticket"].as_str().unwrap();
        assert!(t.len() <= ticket::MAX);
        let player = ticket::check(SECRET, Some(t.as_bytes()), unix()).unwrap();
        assert_eq!((player.account.as_str(), player.name.as_str()), (UID, "Ann"));
        assert_eq!(answer["name"], "Ann");
        assert!(answer["expires"].as_u64().unwrap() >= unix() + 590);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_good_passes_for_this_server() {
        let h = here("only").await;
        let (now, issuer) = (unix(), &h.issuer);
        let other = Issuer::new(issuer.iss(), "k1", SigningKey::from_bytes(&[8; 32]), 600);
        let foreign = Issuer::new("https://id.elsewhere.net", "k1", SigningKey::from_bytes(&[7; 32]), 600);
        for (token, why) in [
            (issuer.sign("ann", UID, "Ann", "https://another.example.net", now), StatusCode::UNAUTHORIZED),
            (issuer.sign("ann", UID, "Ann", ME, now - 3600), StatusCode::UNAUTHORIZED),
            (other.sign("ann", UID, "Ann", ME, now), StatusCode::UNAUTHORIZED),
            (foreign.sign("ann", UID, "Ann", ME, now), StatusCode::UNAUTHORIZED),
            (issuer.sign("ann", "", "Ann", ME, now), StatusCode::UNAUTHORIZED),
            ("nplnid1.x.y".into(), StatusCode::UNAUTHORIZED),
            (issuer.sign("ann", "not|an|id", "Ann", ME, now), StatusCode::FORBIDDEN),
            (issuer.sign("ann", UID, "Ann|x", ME, now), StatusCode::FORBIDDEN),
        ] {
            assert_eq!(ticket(&h.s, IP, &asking(&token)).err().unwrap().0, why, "{token}");
        }
        assert_eq!(ticket(&h.s, IP, &HeaderMap::new()).err().unwrap().0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn not_too_often() {
        let h = here("often").await;
        let pass = asking(&h.issuer.sign("ann", UID, "Ann", ME, unix()));
        let answers = (0..7).filter(|_| ticket(&h.s, IP, &pass).is_ok()).count();
        assert_eq!(answers, 6, "an account: 6 at once");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_banned_player_is_barred_until_they_may_play_again() {
        let h = here("gone").await;
        for (uid, name) in [(UID, "Ann"), ("bob", "Bob")] {
            ticket(&h.s, IP, &asking(&h.issuer.sign(&name.to_lowercase(), uid, name, ME, unix()))).ok().unwrap();
        }
        let lobby = Arc::new(Mutex::new(Lobby::new(opensmashmp_lobby::Options::new(SECRET.to_vec()))));
        let kept = tokio::spawn(h.s.players.clone().keep(lobby));
        // (they are asked about at once, and then every 30 seconds)
        for _ in 0..350 {
            if !h.s.players.seated().contains_key("bob") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(h.s.players.seated().keys().cloned().collect::<Vec<_>>(), [UID]);
        let old = h.issuer.sign("bob", "bob", "Bob", ME, unix() - 10);
        assert_eq!(ticket(&h.s, IP, &asking(&old)).err().unwrap().0, StatusCode::UNAUTHORIZED, "a pass from before");
        assert!(ticket(&h.s, IP, &asking(&h.issuer.sign("bob", "bob", "Bob", ME, unix() + 5))).is_ok(), "a new one");
        kept.abort();
        h.s.players.forget(&[UID.into()], unix() + 3600);
        assert_eq!(h.s.players.seated().keys().cloned().collect::<Vec<_>>(), [UID], "Ann is still in the lobby");
        assert_eq!(h.s.players.server.left("bob"), code::GONE, "Bob's ticket ended, and nobody of that name is in it");
    }

    #[test]
    fn the_bearer() {
        let mut h = HeaderMap::new();
        for (value, token) in
            [("Bearer abc", Some("abc")), ("bearer  abc ", Some("abc")), ("Basic abc", None), ("Bearer ", None)]
        {
            h.insert(header::AUTHORIZATION, value.parse().unwrap());
            assert_eq!(bearer(&h), token, "{value}");
        }
    }

    #[tokio::test]
    async fn only_on_this_machine() {
        assert!(listen("0.0.0.0:0".parse().unwrap()).await.is_err());
        assert!(listen("127.0.0.1:0".parse().unwrap()).await.is_ok());
    }
}