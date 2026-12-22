// SPDX-License-Identifier: GPL-3.0-or-later
// After OpenSmash-Ultimate's server (../../../tools/ssbu_online_lobby.py); its authors are in README.md.
//! The OpenSmashMP server: the lobby and relay on a UDP port; on the same TCP port the game's own Online mode, and the
//! players' results over HTTP.

mod beholder;
mod fights;
mod net;
mod online;
mod pages;
mod portal;
mod services;
mod signin;

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use opensmashmp_lobby::{ticket, Options};
use opensmashmp_rules::Results;

const HELP: &str = "The OpenSmashMP server: a lobby, relay, Online mode and results for OpenSmash-Ultimate.
Built on NobodyPlaysLonelyNow by anarqz, https://github.com/InfinityMP/NobodyPlaysLonelyNow
GNU AGPL, version 3 or later. Source: https://github.com/InfinityMP/OpenSmashMP

opensmashmp --ticket-secret-file FILE [options]

  --ticket-secret-file FILE  what lobby tickets are signed with, 16 bytes or more (required)
  --bind ADDRESS             the address to listen on (default 0.0.0.0)
  --port PORT                its UDP and TCP port (default 39421)
  --db FILE                  the players' results, an SQLite file (default opensmashmp.db)
  --min-client-level N       the lowest online level of a game let in (default 2: OpenSmash 0.6.3's)
  --per-address N            players at most from one internet address (default 8)
  --flood MODE               a player who floods the server: watch (only logged: \"flooding (watch only): would
                             kick\", \"flooding ended\"), enforce (refused, kicked and timed out: 10 min, 1 h, then 24 h) or
                             off; default NEX_FLOOD's value (the Online mode's, of the same environment), else watch

Signing in with an Infinity account (off without --signin-bind):
  --signin-bind ADDRESS:PORT where POST /signin/v1/ticket turns an identity token into a lobby ticket: on this
                             machine only, behind an HTTPS front (e.g. 127.0.0.1:39422)
  --audience URL             this server as identity tokens address it (required with --signin-bind)
  --identity URL             the Identity Provider (default https://id.infinitymp.dev)
  --also-issuer URL          (has no effect any more: Infinity's former address is known without it)
  --ticket-minutes N         how long a lobby ticket lasts (default 10)
  --portal-token-file FILE   the official seats' stats token: with it, the Infinity portal reads GET /seat/v1/lobbies,
                             GET /seat/v1/players/GAMERTAG and GET /seat/v1/fights on the sign-in listener (needs
                             --signin-bind)

Listing at a Beholder (off without --beholder; with --signin-bind, --endpoint and --audience are the same URL):
  --beholder URL             the Beholder (e.g. https://beholder.anarqz.dev)
  --endpoint URL             what players reach: https://host, the host the game plays on (required with --beholder)
  --name TEXT                the server's name there (default OpenSmashMP)
  --region TEXT              its region there (default none)
  --capacity N               players at most, as listed (default 1000)
  --beholder-key FILE        this server's own key, made the first time (default beholder.key beside --db). The network's
                             public keys are kept beside it, so that players get in while the network is down

RUST_LOG sets what is logged (default info).";

struct Settings {
    bind: IpAddr,
    port: u16,
    db: PathBuf,
    lobby: Options,
    signin: Option<SocketAddr>,
    audience: Option<String>,
    identity: String,
    ticket_minutes: u64,
    portal_token: Option<Vec<u8>>,
    beholder: Option<String>,
    endpoint: Option<String>,
    name: String,
    region: String,
    capacity: u32,
    beholder_key: Option<PathBuf>,
}

/// A URL a setting takes: https, or http on this machine (tests).
fn url(name: &str, value: &str) -> Result<String, String> {
    let ok = value.starts_with("https://") || value.starts_with("http://127.0.0.1") || value.starts_with("http://localhost");
    if !ok || value.contains(char::is_whitespace) {
        return Err(format!("{name}: an https:// URL, not {value}"));
    }
    Ok(value.trim_end_matches('/').to_string())
}

fn read<T: std::str::FromStr>(name: &str, value: &str) -> Result<T, String> {
    value.parse().map_err(|_| format!("{name}: not a value it takes: {value}"))
}

/// The secret in a file, without the end of its line.
fn secret(file: &str) -> Result<Vec<u8>, String> {
    let mut secret = std::fs::read(file).map_err(|e| format!("cannot read the ticket secret {file}: {e}"))?;
    while matches!(secret.last(), Some(b'\r' | b'\n')) {
        secret.pop();
    }
    if secret.len() < ticket::SECRET_MIN {
        return Err(format!("the ticket secret {file} is shorter than {} bytes", ticket::SECRET_MIN));
    }
    Ok(secret)
}

fn settings(args: impl IntoIterator<Item = String>) -> Result<Settings, String> {
    let mut key = None;
    let mut s = Settings {
        bind: [0, 0, 0, 0].into(),
        port: 39421,
        db: "opensmashmp.db".into(),
        lobby: Options::new(Vec::new()),
        signin: None,
        audience: None,
        identity: "https://id.infinitymp.dev".into(),
        ticket_minutes: 10,
        portal_token: None,
        beholder: None,
        endpoint: None,
        name: "OpenSmashMP".into(),
        region: String::new(),
        capacity: 1000,
        beholder_key: None,
    };
    if let Ok(mode) = std::env::var("NEX_FLOOD") {
        s.lobby.flood = mode.parse().unwrap_or_default();
    }
    let mut args = args.into_iter();
    while let Some(name) = args.next() {
        let value = args.next().ok_or_else(|| format!("{name}: its value is missing"))?;
        match name.as_str() {
            "--ticket-secret-file" => key = Some(secret(&value)?),
            "--bind" => s.bind = read(&name, &value)?,
            "--port" => s.port = read(&name, &value)?,
            "--db" => s.db = value.into(),
            "--min-client-level" => s.lobby.min_client_level = read(&name, &value)?,
            "--per-address" => s.lobby.per_host = read(&name, &value)?,
            "--flood" => s.lobby.flood = read(&name, &value)?,
            "--signin-bind" => s.signin = Some(read(&name, &value)?),
            "--audience" => s.audience = Some(url(&name, &value)?),
            "--identity" => s.identity = url(&name, &value)?,
            "--also-issuer" => drop(url(&name, &value)?),
            "--ticket-minutes" => s.ticket_minutes = read(&name, &value)?,
            "--portal-token-file" => s.portal_token = Some(portal::token(&value)?),
            "--beholder" => s.beholder = Some(url(&name, &value)?),
            "--endpoint" => s.endpoint = Some(url(&name, &value)?),
            "--name" => s.name = value,
            "--region" => s.region = value,
            "--capacity" => s.capacity = read(&name, &value)?,
            "--beholder-key" => s.beholder_key = Some(value.into()),
            _ => return Err(format!("{name}: no such option (--help lists them)")),
        }
    }
    s.lobby.secret = key.ok_or("--ticket-secret-file is required: only signed-in players can join")?;
    if s.signin.is_some() && s.audience.is_none() {
        return Err("--signin-bind needs --audience: tokens addressed to this server".into());
    }
    if s.portal_token.is_some() && s.signin.is_none() {
        return Err("--portal-token-file needs --signin-bind: the portal reads on that listener".into());
    }
    if !(1..=60).contains(&s.ticket_minutes) {
        return Err("--ticket-minutes: from 1 to 60".into());
    }
    if s.beholder.is_some() && s.endpoint.is_none() {
        return Err("--beholder needs --endpoint: what players reach".into());
    }
    if s.beholder.is_some() && s.signin.is_some() && s.endpoint != s.audience {
        return Err("--endpoint and --audience: the same URL, which players connect to and their passes name".into());
    }
    Ok(s)
}

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().skip(1).any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    // (colours only on a terminal, and never with NO_COLOR: a service manager's journal gets plain lines)
    let colour = std::io::IsTerminal::is_terminal(&std::io::stderr()) && std::env::var_os("NO_COLOR").is_none();
    tracing_subscriber::fmt().with_env_filter(filter).with_ansi(colour).with_writer(std::io::stderr).init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("opensmashmp: {why}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let s = settings(std::env::args().skip(1))?;
    let (secret, flood) = (s.lobby.secret.clone(), s.lobby.flood);
    let infinity = match s.audience.clone().filter(|_| s.signin.is_some()).or(s.endpoint.clone()) {
        Some(address) if s.signin.is_some() || s.beholder.is_some() => Some(infinity_server(&s, address)?),
        _ => None,
    };
    let results = Results::open(&s.db).map_err(|e| format!("cannot open {}: {e}", s.db.display()))?;
    let server = net::Server::bind(s.bind, s.port, s.lobby, results)
        .await
        .map_err(|e| format!("cannot listen on {} port {}: {e}", s.bind, s.port))?;
    tracing::info!(at = %server.at(), db = %s.db.display(), "lobby open (UDP), Online mode, results and status (TCP)");
    tracing::info!(mode = ?flood, "flooding: every caller's calls counted, 300 at once and 10 a second");
    let mut beside = tokio::task::JoinSet::new();
    if let (Some(at), Some(infinity)) = (s.signin, &infinity) {
        let tcp = signin::listen(at).await.map_err(|e| format!("cannot listen for sign-ins on {at}: {e}"))?;
        let players = Arc::new(signin::Players::new(infinity.clone(), s.ticket_minutes * 60));
        tracing::info!(%at, audience = s.audience, identity = s.identity, "sign-in open (HTTP, this machine only): POST /signin/v1/ticket");
        let mut router = signin::router(players.clone(), secret, server.lobby());
        if let Some(token) = s.portal_token.clone() {
            let fights = Arc::new(fights::Fights::default());
            beside.spawn(fights.clone().keep(server.lobby(), server.watch().1));
            router = router.merge(portal::router(token, server.lobby(), server.watch().1, fights));
            tracing::info!(%at, "the Infinity portal's pages (its token only): GET /seat/v1/lobbies, \
                /seat/v1/players/GAMERTAG, /seat/v1/fights");
        }
        beside.spawn(signin::serve(tcp, router));
        beside.spawn(players.keep(server.lobby()));
    }
    if let (Some(beholder), Some(infinity)) = (&s.beholder, infinity) {
        let listing = beholder::Settings {
            name: s.name.clone(),
            region: s.region.clone(),
            capacity: s.capacity,
            port: server.at().port(),
        };
        tracing::info!(beholder, endpoint = s.endpoint, "listed every 30 s");
        let (status, online) = server.watch();
        beside.spawn(listing.keep(infinity, status, online));
    }
    tokio::select! {
        () = server.run() => {}
        () = stopped() => tracing::info!("stopped"),
    }
    Ok(())
}

/// This server as the Infinity network knows it, by the address players connect to.
fn infinity_server(s: &Settings, address: String) -> Result<Arc<infinity::server::Server>, String> {
    let beside_db = || s.db.parent().unwrap_or(Path::new("")).join("beholder.key");
    let config = infinity::server::Config {
        game: "opensmashmp".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        address,
        key_file: s.beholder_key.clone().unwrap_or_else(beside_db),
        identity: s.identity.clone(),
        beholder: s.beholder.clone().unwrap_or_default(),
        log: infinity::Log::new(|line| tracing::info!("infinity: {line}")),
        ..Default::default()
    };
    infinity::server::Server::open(config).map(Arc::new)
}

/// Ctrl+C, or a service manager's SIGTERM.
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(args: &[&str]) -> Result<Settings, String> {
        settings(args.iter().map(ToString::to_string))
    }

    #[test]
    fn never_open_to_all() {
        assert!(with(&[]).is_err());
        assert!(with(&["--ticket-secret-file", "no such file"]).is_err());
        let file = std::env::temp_dir().join(format!("opensmashmp-secret-{}", std::process::id()));
        let name = file.to_str().unwrap();
        for short in [&b""[..], b"\n", b"fifteen bytes..\r\n"] {
            std::fs::write(&file, short).unwrap();
            assert!(with(&["--ticket-secret-file", name]).is_err());
        }
        std::fs::write(&file, b"sixteen bytes...\r\n").unwrap();
        let s = with(&["--port", "5", "--ticket-secret-file", name, "--min-client-level", "3"]).ok().unwrap();
        assert_eq!((s.port, s.lobby.min_client_level, &s.lobby.secret[..]), (5, 3, &b"sixteen bytes..."[..]));
        let s = with(&["--ticket-secret-file", name, "--flood", "enforce"]).ok().unwrap();
        assert_eq!(s.lobby.flood, opensmashmp_lobby::flood::Mode::Enforce);
        assert!(with(&["--ticket-secret-file", name, "--flood", "kick"]).is_err());
        for bad in [&["--port"][..], &["--port", "x"], &["--open", "1"]] {
            assert!(with(bad).is_err());
        }
        std::fs::remove_file(file).unwrap();
    }
}
