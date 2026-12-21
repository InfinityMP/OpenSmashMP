// SPDX-License-Identifier: GPL-3.0-or-later
//! What the server answers over HTTP. A player is the account of the lobby ticket in `X-OpenSmash-Ticket`.
//!
//! - `POST /match/played`, signed in: a match this game played online ([`opensmashmp_rules::report`]);
//! - `GET /mastery/me`, signed in: the account's points, games and wins with each fighter;
//! - `GET /mastery.json`: the accounts with the most points;
//! - `GET /status.json`: how many players, rooms and matches.
//!
//! Every request counts against its caller for flooding ([`opensmashmp_lobby::flood`]): the ticket's account, else the
//! address.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Request, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{map_response, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use opensmashmp_lobby::{ticket, Bucket, Caller, Lobby, Status};
use opensmashmp_rules::{Answer, Report, Results};
use serde_json::{json, Value};
use tokio::sync::watch;
use tracing::{error, info};

use crate::online::{locked, Online};

const MAX_BODY: usize = 4096;
/// Signed-in requests a second from one address, and how many at once.
const RATE: (f64, f64) = (1.0, 30.0);

/// Where a connection comes from.
#[derive(Clone, Copy)]
pub struct From(pub IpAddr);

struct Shared {
    secret: Vec<u8>,
    results: Arc<Mutex<Results>>,
    online: Arc<Online>,
    status: watch::Receiver<Status>,
    rates: Mutex<HashMap<IpAddr, Bucket>>,
    lobby: Arc<Mutex<Lobby>>,
}

type Server = State<Arc<Shared>>;

/// An answer that is not what was asked for.
struct Refused(StatusCode, &'static str);

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, body(&json!({"error": self.1}))).into_response()
    }
}

fn body(v: &Value) -> impl IntoResponse {
    text(v.to_string())
}

fn text(json: String) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/json")], json)
}

pub fn router(
    secret: Vec<u8>,
    results: Arc<Mutex<Results>>,
    status: watch::Receiver<Status>,
    online: Arc<Online>,
    lobby: Arc<Mutex<Lobby>>,
) -> Router {
    let shared = Arc::new(Shared { secret, results, online, status, rates: Mutex::default(), lobby });
    let none = || async { Refused(StatusCode::NOT_FOUND, "not found") };
    let method = || async { Refused(StatusCode::METHOD_NOT_ALLOWED, "method not allowed") };
    Router::new()
        .route("/match/played", post(played).fallback(method))
        .route("/mastery/me", get(me).fallback(method))
        .route("/mastery.json", get(top).fallback(method))
        .route("/status.json", get(counts).fallback(method))
        .fallback(none)
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(map_response(with_headers))
        .layer(axum::middleware::from_fn_with_state(shared.clone(), whose))
        .with_state(shared)
}

/// Behind the HTTPS front on this machine, the caller's address is the last one it names. The request is counted
/// against its caller, and refused if that one floods.
async fn whose(State(shared): Server, Extension(From(ip)): Extension<From>, mut request: Request, next: Next) -> Response {
    let named = request.headers().get_all("x-forwarded-for").iter().next_back();
    let named = named.and_then(|v| v.to_str().ok()?.rsplit(',').next()?.trim().parse().ok());
    let ip = named.filter(|_| ip.is_loopback()).unwrap_or(ip);
    let method = match request.uri().path() {
        "/match/played" => "http /match/played",
        "/mastery/me" => "http /mastery/me",
        "/mastery.json" => "http /mastery.json",
        "/status.json" => "http /status.json",
        _ => "http other",
    };
    let ticket = request.headers().get("x-opensmash-ticket").map(HeaderValue::as_bytes);
    let player = ticket.and_then(|t| ticket::check(&shared.secret, Some(t), unix()).ok());
    let who = match &player {
        Some(p) => Caller::Player { account: &p.account, name: &p.name, from: ip },
        None => Caller::Address(ip),
    };
    let counted = locked(&shared.lobby).call(who, method, Instant::now());
    if let Err(why) = counted {
        return with_headers((StatusCode::TOO_MANY_REQUESTS, body(&json!({"error": why}))).into_response()).await;
    }
    request.extensions_mut().insert(From(ip));
    next.run(request).await
}

async fn with_headers(mut answer: Response) -> Response {
    for (name, value) in [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        answer.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    answer
}

fn unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The signed-in player a request is from, and their address.
struct Player(ticket::Player, IpAddr);

#[axum::async_trait]
impl FromRequestParts<Arc<Shared>> for Player {
    type Rejection = Refused;

    async fn from_request_parts(parts: &mut Parts, shared: &Arc<Shared>) -> Result<Self, Refused> {
        let From(ip) = *parts.extensions.get().expect("set by whose()");
        if !shared.allowed(ip, Instant::now()) {
            return Err(Refused(StatusCode::TOO_MANY_REQUESTS, "too many requests"));
        }
        let headers: &HeaderMap = &parts.headers;
        let ticket = headers.get("x-opensmash-ticket").map(HeaderValue::as_bytes);
        match ticket::check(&shared.secret, ticket, unix()) {
            Ok(player) => Ok(Player(player, ip)),
            Err(_) => Err(Refused(StatusCode::FORBIDDEN, "not signed in")),
        }
    }
}

impl Shared {
    fn allowed(&self, ip: IpAddr, now: Instant) -> bool {
        let mut rates = self.rates.lock().expect("not poisoned");
        if rates.len() > 4096 {
            rates.retain(|_, b| b.idle_for(now).as_secs_f64() < RATE.1 / RATE.0);
        }
        rates.entry(ip).or_insert_with(|| Bucket::new(RATE.0, RATE.1, now)).take(now, 1.0)
    }

    /// Something of the results, off the threads that carry the matches.
    async fn results<T: Send + 'static>(
        self: Arc<Self>,
        ask: impl FnOnce(&mut Results, i64) -> Result<T, Box<dyn std::error::Error>> + Send + 'static,
    ) -> Result<T, Refused> {
        let done = tokio::task::spawn_blocking(move || {
            // (a panic in between leaves nothing half done: SQLite undoes it)
            let mut results = self.results.lock().unwrap_or_else(|p| p.into_inner());
            ask(&mut results, unix() as i64).map_err(|e| e.to_string())
        });
        done.await.unwrap_or_else(|e| Err(e.to_string())).map_err(|e| {
            error!("the results: {e}");
            Refused(StatusCode::SERVICE_UNAVAILABLE, "try again later") // (the game sends its report again)
        })
    }
}

async fn played(
    State(shared): Server,
    Player(player, ip): Player,
    body_: Result<Bytes, axum::extract::rejection::BytesRejection>,
) -> Result<Response, Refused> {
    let data = body_.map_err(|e| match e.status() {
        StatusCode::PAYLOAD_TOO_LARGE => Refused(StatusCode::PAYLOAD_TOO_LARGE, "too large"),
        _ => Refused(StatusCode::BAD_REQUEST, "bad data"),
    })?;
    let report = Report::from_body(&data).ok_or(Refused(StatusCode::BAD_REQUEST, "bad data"))?;
    let (id, mode, name) = (report.id.clone(), report.mode, player.name.clone());
    let opponent = shared.online.opponent(&player.account);
    let answer = shared
        .results(move |r, now| Ok(r.report(&player.account, &player.name, ip, opponent.as_deref(), &report, now)?))
        .await?;
    match answer {
        Answer::TooSoon => Err(Refused(StatusCode::TOO_MANY_REQUESTS, "too many reports")),
        Answer::Taken { new, points } => {
            info!(id, mode = mode.name(), player = name, points = points.name(), "match reported");
            Ok(body(&json!({"ok": true, "counted": new, "mastery": points.name()})).into_response())
        }
    }
}

async fn me(State(shared): Server, Player(player, _): Player) -> Result<Response, Refused> {
    let mine = shared.results(move |r, _| Ok(r.me(&player.account)?)).await?;
    Ok(body(&mine).into_response())
}

async fn top(State(shared): Server) -> Result<Response, Refused> {
    Ok(text(shared.results(|r, now| Ok(r.top(now)?)).await?).into_response())
}

async fn counts(State(shared): Server) -> Result<Response, Refused> {
    let s = *shared.status.borrow();
    let at = shared.clone();
    let (matches, updated) = shared.results(|r, now| Ok((r.matches(now)?, r.time_text(now)?))).await?;
    let (online_rooms, online_playing) = at.online.playing();
    let counts = json!({"updated": updated, "online": s.online, "rooms": s.rooms, "open_rooms": s.open_rooms,
        "playing": s.playing, "searching": s.searching,
        "online_rooms": online_rooms, "online_playing": online_playing, "matches": matches});
    Ok(body(&counts).into_response())
}
