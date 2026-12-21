// SPDX-License-Identifier: GPL-3.0-or-later
// After Diablo3MP's rust/server/src/announce.rs. The format: InfinityMP/beholder, docs/API.md (v2).
//! Lists this server at a Beholder, where players' launchers find it: a signed announcement every 30 seconds.
//!
//! The listing is the server's own key, kept in a file beside its results (made the first time). Its id, the key in
//! URL-safe base64, is what a Beholder's operator names to mark the server official. The announcement says how many
//! players are in the lobby, and in `meta`: `rooms` and `playing` (the lobby's and Online mode's together), and
//! `lobbyPort`, the UDP and TCP port the game plays on, at the host of `endpoint`.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use opensmashmp_lobby::Status;
use serde_json::json;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::online::Online;

const GAME: &str = "opensmashmp";
const EVERY: Duration = Duration::from_secs(30);
const TIMEOUT: Duration = Duration::from_secs(10);

pub struct Settings {
    /// The Beholder's base URL.
    pub url: String,
    pub name: String,
    pub region: String,
    /// What players reach: `https://host`, the host the game plays on.
    pub endpoint: String,
    /// The Identity Provider its players sign in with.
    pub identity: String,
    pub capacity: u32,
    pub port: u16,
}

pub struct Listing {
    key: SigningKey,
    s: Settings,
}

/// What the announcement counts.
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

impl Listing {
    /// The listing whose key is in `key_file`, made now when there is none.
    pub fn open(key_file: &Path, s: Settings) -> Result<Listing, String> {
        let shown = key_file.display();
        if !key_file.exists() {
            let mut seed = [0; 32];
            getrandom::getrandom(&mut seed).map_err(|e| format!("no key for the Beholder: {e}"))?;
            write_private(key_file, &seed).map_err(|e| format!("cannot write {shown}: {e}"))?;
            info!(file = %shown, "a new key for the Beholder");
        }
        let seed = std::fs::read(key_file).map_err(|e| format!("cannot read {shown}: {e}"))?;
        let seed: [u8; 32] = seed.try_into().map_err(|_| format!("{shown} holds no key (32 bytes)"))?;
        Ok(Listing { key: SigningKey::from_bytes(&seed), s })
    }

    /// The listing's id at the Beholder: what its operator names in `official_keys`.
    pub fn id(&self) -> String {
        B64URL.encode(self.key.verifying_key().as_bytes())
    }

    /// The announcement and its signature.
    fn signed(&self, c: Counts, now: u64) -> (String, String) {
        let body = json!({
            "publicKey": B64.encode(self.key.verifying_key().as_bytes()),
            "issuedAt": now,
            "name": self.s.name,
            "region": self.s.region,
            "version": env!("CARGO_PKG_VERSION"),
            "players": c.players.min(self.s.capacity as usize),
            "capacity": self.s.capacity,
            "endpoint": self.s.endpoint,
            "identity": self.s.identity,
            "meta": {"rooms": c.rooms, "arenas": c.arenas, "searching": c.searching, "playing": c.playing,
                "lobbyPort": self.s.port},
        })
        .to_string();
        let signature = self.key.sign(format!("beholder-v2\nannounce\n{GAME}\n\n{body}").as_bytes());
        (body, B64.encode(signature.to_bytes()))
    }

    /// Runs for good.
    pub async fn keep(self, status: watch::Receiver<Status>, online: Arc<Online>) {
        let http = reqwest::Client::builder().timeout(TIMEOUT).build().expect("an HTTP client");
        let url = format!("{}/v2/{GAME}/announce", self.s.url.trim_end_matches('/'));
        let mut last = None;
        let mut every = tokio::time::interval(EVERY);
        loop {
            every.tick().await;
            let s = *status.borrow();
            let counts = Counts::of(s, &online);
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let (body, signature) = self.signed(counts, now);
            let sent = http
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Beholder-Signature", signature)
                .body(body)
                .send()
                .await;
            let state = match sent {
                Ok(answer) if answer.status().is_success() => "listed".to_string(),
                Ok(answer) => {
                    let code = answer.status().as_u16();
                    format!("refused: {code} {}", answer.text().await.unwrap_or_default())
                }
                Err(e) => format!("no answer: {e}"),
            };
            if last.as_ref() != Some(&state) {
                if state == "listed" {
                    info!(id = self.id(), "beholder: listed");
                } else {
                    warn!("beholder: {state}");
                }
                last = Some(state);
            }
        }
    }
}

/// A file only its owner reads.
fn write_private(file: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    open.open(file)?.write_all(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    fn settings() -> Settings {
        Settings {
            url: "https://beholder.example.net".into(),
            name: "OpenSmashMP".into(),
            region: "sa-east".into(),
            endpoint: "https://opensmashmp.example.net".into(),
            identity: "https://id.example.net".into(),
            capacity: 1000,
            port: 39421,
        }
    }

    #[test]
    fn announcements_are_signed() {
        let dir = std::env::temp_dir().join(format!("opensmashmp-beholder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("beholder.key");
        let l = Listing::open(&file, settings()).unwrap();
        let again = Listing::open(&file, settings()).unwrap();
        assert_eq!(l.id(), again.id(), "the same key from its file");
        assert_eq!(l.id().len(), 43);

        let (body, signature) = l.signed(Counts { players: 3, rooms: 2, arenas: 1, searching: 1, playing: 4 }, 1_800_000_000);
        let message = format!("beholder-v2\nannounce\nopensmashmp\n\n{body}");
        let public: [u8; 32] = B64URL.decode(l.id()).unwrap().try_into().unwrap();
        let signature: [u8; 64] = B64.decode(signature).unwrap().try_into().unwrap();
        VerifyingKey::from_bytes(&public).unwrap().verify(message.as_bytes(), &Signature::from_bytes(&signature)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!((v["players"].as_u64(), v["meta"]["rooms"].as_u64()), (Some(3), Some(2)));
        assert_eq!((v["meta"]["playing"].as_u64(), v["meta"]["lobbyPort"].as_u64()), (Some(4), Some(39421)));
        assert_eq!((v["meta"]["arenas"].as_u64(), v["meta"]["searching"].as_u64()), (Some(1), Some(1)));
        assert_eq!(v["endpoint"], "https://opensmashmp.example.net");

        std::fs::write(&file, b"short").unwrap();
        assert!(Listing::open(&file, settings()).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
