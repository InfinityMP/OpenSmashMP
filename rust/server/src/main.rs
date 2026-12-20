// SPDX-License-Identifier: GPL-3.0-or-later
// After OpenSmash-Ultimate's server (../../../tools/ssbu_online_lobby.py); its authors are in README.md.
//! The OpenSmashMP server: the lobby and relay on a UDP port; on the same TCP port the game's own Online mode, and the
//! players' results over HTTP.

mod net;
mod online;
mod pages;
mod services;

use std::net::IpAddr;
use std::path::PathBuf;
use std::process::ExitCode;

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

RUST_LOG sets what is logged (default info).";

struct Settings {
    bind: IpAddr,
    port: u16,
    db: PathBuf,
    lobby: Options,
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
    let mut s =
        Settings { bind: [0, 0, 0, 0].into(), port: 39421, db: "opensmashmp.db".into(), lobby: Options::new(Vec::new()) };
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
            _ => return Err(format!("{name}: no such option (--help lists them)")),
        }
    }
    s.lobby.secret = key.ok_or("--ticket-secret-file is required: only signed-in players can join")?;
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
    let results = Results::open(&s.db).map_err(|e| format!("cannot open {}: {e}", s.db.display()))?;
    let server = net::Server::bind(s.bind, s.port, s.lobby, results)
        .await
        .map_err(|e| format!("cannot listen on {} port {}: {e}", s.bind, s.port))?;
    tracing::info!(at = %server.at(), db = %s.db.display(), "lobby open (UDP), Online mode, results and status (TCP)");
    tokio::select! {
        () = server.run() => {}
        () = stopped() => tracing::info!("stopped"),
    }
    Ok(())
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
        for bad in [&["--port"][..], &["--port", "x"], &["--open", "1"]] {
            assert!(with(bad).is_err());
        }
        std::fs::remove_file(file).unwrap();
    }
}
